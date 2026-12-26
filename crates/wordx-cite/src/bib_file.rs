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

fn parse_single_bib_file(path: &Path) -> Result<Vec<BibEntry>, CiteError> {
    let raw = wordx_span::read_text_file_bom_aware(path)?;
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim_start();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let is_json =
        ext.eq_ignore_ascii_case("json") || trimmed.starts_with('[') || trimmed.starts_with('{');
    let is_ris = !is_json && (ext.eq_ignore_ascii_case("ris") || trimmed.starts_with("TY  -"));

    if is_json {
        parse_csl_json(&raw)
    } else if is_ris {
        parse_ris(&raw)
    } else {
        parse_bibtex(&raw)
    }
}

impl BibFileBackend {
    /// Opens and parses a `.bib`, `.ris`, or CSL-JSON (`.json`) bibliography file (read-only),
    /// or scans a directory non-recursively for sorted non-hidden `.bib`, `.ris`, and `.json` files
    /// (preferring `.bib` over `.ris`/`.json` on duplicate citation keys).
    pub fn open(path: &Path) -> Result<Self, CiteError> {
        if path.is_dir() {
            let mut candidates: Vec<(u8, PathBuf)> = Vec::new();
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname.starts_with('.') {
                    continue;
                }
                let priority = match p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("bib") => 0u8,
                    Some("json") => 1u8,
                    Some("ris") => 2u8,
                    _ => continue,
                };
                candidates.push((priority, p));
            }
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let mut entries = Vec::new();
            let mut seen_keys: HashSet<String> = HashSet::new();
            for (_, file_path) in candidates {
                for item in parse_single_bib_file(&file_path)? {
                    if seen_keys.insert(item.key.clone()) {
                        entries.push(item);
                    }
                }
            }
            return Ok(Self {
                path: path.to_path_buf(),
                entries,
            });
        }

        let entries = parse_single_bib_file(path)?;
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

    for field in [
        "container-title",
        "DOI",
        "citation-key",
        "publisher-place",
        "ISBN",
        "ISSN",
        "eprint",
        "arXiv",
    ] {
        if let Some(val) = entry.csl_json.get(field).and_then(|v| v.as_str()) {
            if contains_ci(val, tok_lower) {
                return true;
            }
        }
    }

    for role in ["author", "editor", "translator"] {
        if let Some(people) = entry.csl_json.get(role).and_then(|v| v.as_array()) {
            for p in people {
                for field in [
                    "family",
                    "given",
                    "non-dropping-particle",
                    "dropping-particle",
                    "suffix",
                    "literal",
                ] {
                    if let Some(s) = p.get(field).and_then(|x| x.as_str()) {
                        if contains_ci(s, tok_lower) {
                            return true;
                        }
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
        i += 1;
        let body_start = i;
        let top_brace_depth = usize::from(open_ch == b'{');
        let mut brace_depth = top_brace_depth;
        let mut paren_depth = usize::from(open_ch == b'(');
        let mut in_quotes = false;
        while i < bytes.len() && (brace_depth > 0 || paren_depth > 0) {
            let b = bytes[i];
            if b == b'\\' && i + 1 < bytes.len() {
                let adv = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                i += 1 + adv;
                continue;
            }
            if b == b'"' && brace_depth == top_brace_depth {
                in_quotes = !in_quotes;
            } else if b == b'{' {
                brace_depth += 1;
            } else if b == b'}' {
                if in_quotes {
                    if brace_depth > top_brace_depth {
                        brace_depth -= 1;
                    }
                } else if brace_depth > 0 {
                    brace_depth -= 1;
                    if open_ch == b'{' && brace_depth == 0 {
                        break;
                    }
                }
            } else if !in_quotes && open_ch == b'(' && brace_depth == 0 {
                if b == b'(' {
                    paren_depth += 1;
                } else if b == b')' {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        break;
                    }
                }
            }
            i += 1;
        }
        if brace_depth != 0 || paren_depth != 0 {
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
    let mut raw_fields: HashMap<String, String> = HashMap::new();
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut protected_title_tokens: Vec<String> = Vec::new();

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
        let is_raw_identifier = matches!(
            fname.as_str(),
            "url" | "doi" | "eprint" | "isbn" | "issn" | "urldate" | "date"
        );
        let cleaned = if fname == "title" {
            let (unescaped, protected) = unescape_latex_with_case_tokens(&raw_val, false);
            protected_title_tokens = protected;
            collapse_whitespace(&unescaped)
        } else {
            let (unescaped, _) = unescape_latex_with_case_tokens(&raw_val, is_raw_identifier);
            collapse_whitespace(&unescaped)
        };
        raw_fields.insert(fname.clone(), raw_val);
        fields.insert(fname, cleaned);
        rest = after_val;
    }

    let title = fields.get("title").cloned().unwrap_or_default();
    let date_str = fields.get("date").or_else(|| fields.get("year"));
    let year = fields
        .get("year")
        .or_else(|| fields.get("date"))
        .and_then(|s| extract_year(s))
        .unwrap_or_default();

    let (authors, mut first_author) =
        parse_bibtex_authors(raw_fields.get("author").map(String::as_str).unwrap_or(""));
    let (editors, first_editor) =
        parse_bibtex_authors(raw_fields.get("editor").map(String::as_str).unwrap_or(""));
    let (translators, _) = parse_bibtex_authors(
        raw_fields
            .get("translator")
            .map(String::as_str)
            .unwrap_or(""),
    );
    if first_author.is_empty() {
        first_author = if !first_editor.is_empty() {
            first_editor
        } else {
            "Unknown".to_string()
        };
    }

    let uri = format!("urn:wordx:bibtex:{key}");
    let mut csl = Map::new();
    csl.insert("id".to_string(), json!(uri));
    csl.insert("citation-key".to_string(), json!(key));
    csl.insert("type".to_string(), json!(bibtex_type_to_csl(entry_type)));
    if !title.is_empty() {
        csl.insert("title".to_string(), json!(title));
    }
    insert_opt(&mut csl, "title-short", fields.get("shorttitle"));
    insert_opt(
        &mut csl,
        "container-title",
        fields
            .get("journaltitle")
            .or_else(|| fields.get("journal"))
            .or_else(|| fields.get("booktitle"))
            .or_else(|| fields.get("maintitle")),
    );
    insert_opt(
        &mut csl,
        "container-title-short",
        fields.get("shortjournal"),
    );
    insert_opt(&mut csl, "collection-title", fields.get("series"));
    insert_opt(&mut csl, "volume", fields.get("volume"));
    insert_opt(
        &mut csl,
        "issue",
        fields.get("number").or_else(|| fields.get("issue")),
    );
    insert_opt(&mut csl, "page", fields.get("pages"));
    insert_opt(&mut csl, "edition", fields.get("edition"));
    insert_opt(&mut csl, "chapter-number", fields.get("chapter"));
    insert_opt(&mut csl, "DOI", fields.get("doi"));
    insert_opt(&mut csl, "URL", fields.get("url"));
    insert_opt(&mut csl, "ISBN", fields.get("isbn"));
    insert_opt(&mut csl, "ISSN", fields.get("issn"));
    insert_opt(
        &mut csl,
        "publisher",
        fields
            .get("publisher")
            .or_else(|| fields.get("institution"))
            .or_else(|| fields.get("school"))
            .or_else(|| fields.get("organization")),
    );
    insert_opt(
        &mut csl,
        "publisher-place",
        fields.get("location").or_else(|| fields.get("address")),
    );
    insert_opt(&mut csl, "abstract", fields.get("abstract"));
    insert_opt(&mut csl, "keyword", fields.get("keywords"));
    insert_opt(
        &mut csl,
        "language",
        fields.get("language").or_else(|| fields.get("langid")),
    );
    insert_opt(&mut csl, "genre", fields.get("type"));

    let eprint_type = fields
        .get("eprinttype")
        .or_else(|| fields.get("archiveprefix"));
    insert_opt(&mut csl, "eprint", fields.get("eprint"));
    insert_opt(&mut csl, "eprinttype", eprint_type);
    if let Some(ep) = fields
        .get("eprint")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let ep_ty_lower = eprint_type.map(|s| s.trim().to_ascii_lowercase());
        match ep_ty_lower.as_deref() {
            Some("arxiv") => {
                csl.insert("arXiv".to_string(), json!(ep));
            }
            Some("pmid") | Some("pubmed") => {
                csl.insert("PMID".to_string(), json!(ep));
            }
            Some("pmcid") => {
                csl.insert("PMCID".to_string(), json!(ep));
            }
            None if looks_like_arxiv_id(ep) => {
                csl.insert("arXiv".to_string(), json!(ep));
            }
            _ => {}
        }
    }

    if let Some(urldate) = fields.get("urldate") {
        if let Some(csl_date) = parse_date_to_csl_value(urldate) {
            csl.insert("accessed".to_string(), csl_date);
        }
    }
    insert_opt(
        &mut csl,
        "_record_number",
        fields
            .get("note")
            .filter(|n| n.starts_with('#'))
            .map(|n| n.trim_start_matches('#').to_string())
            .as_ref(),
    );
    if !protected_title_tokens.is_empty() {
        csl.insert(
            "_case_protected_tokens".to_string(),
            json!(protected_title_tokens),
        );
    }
    if matches!(
        entry_type,
        "phdthesis" | "mastersthesis" | "techreport" | "thesis" | "report" | "dataset" | "software"
    ) {
        csl.insert("_bibtex_type".to_string(), json!(entry_type));
    }

    if !authors.is_empty() {
        csl.insert("author".to_string(), Value::Array(authors));
    }
    if !editors.is_empty() {
        csl.insert("editor".to_string(), Value::Array(editors));
    }
    if !translators.is_empty() {
        csl.insert("translator".to_string(), Value::Array(translators));
    }
    if let Some(csl_issued) = date_str.and_then(|d| parse_date_to_csl_value(d)) {
        csl.insert("issued".to_string(), csl_issued);
    } else if let Ok(y) = year.parse::<i64>() {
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
                    let adv = rest[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += 1 + adv;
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
                    let adv = rest[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += 1 + adv;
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

fn is_single_braced_group(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'{' || bytes[bytes.len() - 1] != b'}' {
        return false;
    }
    let mut depth = 1usize;
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let adv = s[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + adv;
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
        } else if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return i == bytes.len() - 1;
            }
        }
        i += 1;
    }
    false
}

fn parse_bibtex_authors(raw: &str) -> (Vec<Value>, String) {
    if raw.trim().is_empty() {
        return (Vec::new(), String::new());
    }
    let mut authors = Vec::new();
    let mut first_family = String::new();

    for raw_part in split_authors_and(raw) {
        let raw_trimmed = raw_part.trim();
        if raw_trimmed.is_empty() {
            continue;
        }
        if is_single_braced_group(raw_trimmed) {
            let interior = &raw_trimmed[1..raw_trimmed.len() - 1];
            let trimmed = collapse_whitespace(&unescape_latex(interior));
            if trimmed.is_empty() {
                continue;
            }
            if first_family.is_empty() {
                first_family = trimmed.clone();
            }
            authors.push(json!({ "literal": trimmed }));
            continue;
        }
        let trimmed = collapse_whitespace(&unescape_latex(raw_trimmed));
        if trimmed.is_empty() {
            continue;
        }
        let parsed = split_bibtex_person_name(&trimmed);
        if first_family.is_empty() {
            first_family = match parsed.non_dropping_particle {
                Some(ref ndp) => format!("{ndp} {}", parsed.family),
                None => parsed.family.clone(),
            };
        }
        if parsed.given.is_empty()
            && parsed.suffix.is_none()
            && parsed.non_dropping_particle.is_none()
        {
            authors.push(json!({ "literal": parsed.family }));
        } else {
            authors.push(parsed.into_csl_json());
        }
    }

    (authors, first_family)
}

struct ParsedBibPerson {
    family: String,
    given: String,
    suffix: Option<String>,
    non_dropping_particle: Option<String>,
}

impl ParsedBibPerson {
    fn into_csl_json(self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("family".to_string(), json!(self.family));
        if !self.given.is_empty() {
            obj.insert("given".to_string(), json!(self.given));
        }
        if let Some(ndp) = self.non_dropping_particle {
            obj.insert("non-dropping-particle".to_string(), json!(ndp));
        }
        if let Some(sfx) = self.suffix {
            obj.insert("suffix".to_string(), json!(sfx));
        }
        Value::Object(obj)
    }
}

fn split_von_particle(raw_family: &str) -> (Option<String>, String) {
    let words: Vec<&str> = raw_family.split_whitespace().collect();
    if words.len() < 2 {
        return (None, raw_family.trim().to_string());
    }
    let mut von_count = 0usize;
    for w in &words[..words.len() - 1] {
        let starts_lower = w
            .chars()
            .find(|c| c.is_alphabetic())
            .is_some_and(|c| c.is_lowercase());
        if starts_lower {
            von_count += 1;
        } else {
            break;
        }
    }
    if von_count > 0 {
        (
            Some(words[..von_count].join(" ")),
            words[von_count..].join(" "),
        )
    } else {
        (None, raw_family.trim().to_string())
    }
}

/// Parses BibTeX author syntax:
/// - 3+ comma parts: `von Last, Jr., First` -> `family`, `non-dropping-particle`, `suffix`, `given`
/// - 2 comma parts: `von Last, First` -> `family`, `non-dropping-particle`, `given`
/// - 1 part: `First [von] Last` or single literal token.
fn split_bibtex_person_name(name: &str) -> ParsedBibPerson {
    if name.contains(',') {
        let parts: Vec<&str> = name.split(',').map(str::trim).collect();
        let (ndp, fam) = split_von_particle(parts[0]);
        if parts.len() >= 3 {
            let suffix = if parts[1].is_empty() {
                None
            } else {
                Some(parts[1].to_string())
            };
            let given = parts[2..].join(", ").trim().to_string();
            return ParsedBibPerson {
                family: fam,
                given,
                suffix,
                non_dropping_particle: ndp,
            };
        }
        return ParsedBibPerson {
            family: fam,
            given: parts.get(1).copied().unwrap_or("").to_string(),
            suffix: None,
            non_dropping_particle: ndp,
        };
    }

    let tokens: Vec<&str> = name.split_whitespace().collect();
    if tokens.len() >= 2 {
        let mut von_start = None;
        for (idx, tok) in tokens.iter().enumerate().take(tokens.len() - 1) {
            let starts_lower = tok
                .chars()
                .find(|c| c.is_alphabetic())
                .is_some_and(|c| c.is_lowercase());
            if starts_lower && idx > 0 {
                von_start = Some(idx);
                break;
            }
        }
        if let Some(vs) = von_start {
            let giv = tokens[..vs].join(" ");
            let (ndp, fam) = split_von_particle(&tokens[vs..].join(" "));
            return ParsedBibPerson {
                family: fam,
                given: giv,
                suffix: None,
                non_dropping_particle: ndp,
            };
        }
        let Some((last, rest)) = tokens.split_last() else {
            return ParsedBibPerson {
                family: String::new(),
                given: String::new(),
                suffix: None,
                non_dropping_particle: None,
            };
        };
        let fam = (*last).to_string();
        let giv = rest.join(" ");
        ParsedBibPerson {
            family: fam,
            given: giv,
            suffix: None,
            non_dropping_particle: None,
        }
    } else {
        ParsedBibPerson {
            family: name.trim().to_string(),
            given: String::new(),
            suffix: None,
            non_dropping_particle: None,
        }
    }
}

/// Parses RIS `AU  -` author syntax (`Last, First, Jr.`, `Last, First`, or `First Last`).
fn split_ris_person_name(name: &str) -> ParsedBibPerson {
    if name.contains(',') {
        let parts: Vec<&str> = name.split(',').map(str::trim).collect();
        let (ndp, fam) = split_von_particle(parts[0]);
        if parts.len() >= 3 {
            let given = parts[1].to_string();
            let sfx_joined = parts[2..].join(", ");
            let sfx_trim = sfx_joined.trim();
            let suffix = if sfx_trim.is_empty() {
                None
            } else {
                Some(sfx_trim.to_string())
            };
            return ParsedBibPerson {
                family: fam,
                given,
                suffix,
                non_dropping_particle: ndp,
            };
        }
        return ParsedBibPerson {
            family: fam,
            given: parts.get(1).copied().unwrap_or("").to_string(),
            suffix: None,
            non_dropping_particle: ndp,
        };
    }
    split_bibtex_person_name(name)
}

fn is_bib_author_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn split_authors_and(raw: &str) -> Vec<&str> {
    let bytes = raw.as_bytes();
    let mut parts = Vec::new();
    let mut last = 0usize;
    let mut depth = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let adv = raw[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + adv;
            continue;
        }
        match bytes[i] {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b if depth == 0
                && is_bib_author_ws(b)
                && bytes
                    .get(i + 1..i + 4)
                    .is_some_and(|w| w.eq_ignore_ascii_case(b"and"))
                && bytes.get(i + 4).is_some_and(|&nb| is_bib_author_ws(nb)) =>
            {
                parts.push(raw[last..i].trim());
                last = i + 4;
                i = last;
            }
            _ => {
                let adv = raw[i..].chars().next().map_or(1, char::len_utf8);
                i += adv;
            }
        }
    }
    parts.push(raw[last..].trim());
    parts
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
            let parsed = split_ris_person_name(&a);
            if first_author.is_empty() {
                first_author = match parsed.non_dropping_particle {
                    Some(ref ndp) => format!("{ndp} {}", parsed.family),
                    None => parsed.family.clone(),
                };
            }
            if parsed.given.is_empty()
                && parsed.suffix.is_none()
                && parsed.non_dropping_particle.is_none()
            {
                csl_authors.push(json!({ "literal": parsed.family }));
            } else {
                csl_authors.push(parsed.into_csl_json());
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
    if bytes.len() >= 5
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

/// Unescapes LaTeX protection braces, accents (`{\'e}`, `\"o`, `{\u00e9}`), and
/// text macros (`\&`, `\%`, `\aa`, `\emph{...}`) into clean UTF-8 text.
pub fn unescape_latex(s: &str) -> String {
    unescape_latex_with_case_tokens(s, false).0
}

fn unescape_latex_with_case_tokens(s: &str, preserve_tilde: bool) -> (String, Vec<String>) {
    let mut out = String::with_capacity(s.len());
    let mut protected = Vec::new();
    unescape_latex_inner(s, preserve_tilde, 0, &mut out, &mut protected);
    (out, protected)
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let adv = s[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + adv;
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
        } else if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn unescape_latex_inner(
    s: &str,
    preserve_tilde: bool,
    depth: usize,
    out: &mut String,
    protected: &mut Vec<String>,
) {
    if depth > 64 {
        out.push_str(s);
        return;
    }
    let mut i = 0usize;
    while let Some(ch) = s[i..].chars().next() {
        match ch {
            '{' => {
                if let Some(rel_close) = find_matching_brace(&s[i..]) {
                    let group = &s[i + 1..i + rel_close];
                    let is_macro_group = group.trim_start().starts_with('\\');
                    let start_len = out.len();
                    unescape_latex_inner(group, preserve_tilde, depth + 1, out, protected);
                    if !is_macro_group {
                        let rendered = out[start_len..].trim();
                        if !rendered.is_empty()
                            && rendered.chars().any(|c| c.is_ascii_uppercase())
                            && !protected.iter().any(|t| t == rendered)
                        {
                            protected.push(rendered.to_string());
                        }
                    }
                    i += rel_close + 1;
                } else {
                    i += 1;
                }
            }
            '}' => {
                i += 1;
            }
            '~' => {
                out.push(if preserve_tilde { '~' } else { ' ' });
                i += 1;
            }
            '\\' => {
                let rest = &s[i + 1..];
                let Some(next_ch) = rest.chars().next() else {
                    break;
                };
                match next_ch {
                    '&' | '%' | '$' | '#' | '_' | '{' | '}' => {
                        out.push(next_ch);
                        i += 1 + next_ch.len_utf8();
                    }
                    '\\' => {
                        out.push(' ');
                        i += 2;
                    }
                    ' ' | '\t' | ',' | ';' | ':' => {
                        out.push(' ');
                        i += 2;
                    }
                    '!' | '-' | '/' => {
                        i += 2;
                    }
                    '\'' | '`' | '^' | '"' | '~' | '=' | '.' => {
                        let after_cmd = &rest[next_ch.len_utf8()..];
                        let (accented, consumed) = apply_latex_accent(next_ch, after_cmd);
                        out.push_str(&accented);
                        i += 1 + next_ch.len_utf8() + consumed;
                    }
                    'u' if is_unicode_hex_escape(rest) => {
                        let after_u = &rest[1..];
                        if let Some(after_brace) = after_u.strip_prefix('{') {
                            let end = after_brace.find('}').unwrap_or(0);
                            let hex = &after_brace[..end];
                            if let Ok(code) = u32::from_str_radix(hex, 16) {
                                if let Some(c) = char::from_u32(code) {
                                    out.push(c);
                                }
                            }
                            i += 1 + 1 + 1 + end + 1;
                        } else {
                            let hex = &after_u[..4];
                            if let Ok(code) = u32::from_str_radix(hex, 16) {
                                if let Some(c) = char::from_u32(code) {
                                    out.push(c);
                                }
                            }
                            i += 1 + 1 + 4;
                        }
                    }
                    c if is_alpha_accent_cmd(c, &rest[c.len_utf8()..]) => {
                        let after_cmd = &rest[c.len_utf8()..];
                        let (accented, consumed) = apply_latex_accent(c, after_cmd);
                        out.push_str(&accented);
                        i += 1 + c.len_utf8() + consumed;
                    }
                    c if c.is_ascii_alphabetic() => {
                        let cmd_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
                        let cmd = &rest[..cmd_len];
                        let mut after_cmd = &rest[cmd_len..];
                        let ws_len = after_cmd.len() - after_cmd.trim_start().len();
                        let mut consumed = cmd_len;
                        if let Some(mapped) = lookup_latex_macro(cmd) {
                            out.push_str(mapped);
                            if after_cmd.starts_with("{}") {
                                consumed += 2;
                            } else if ws_len > 0 && after_cmd[ws_len..].starts_with('{') {
                                // keep separating space only if needed; empty braces consumed above
                            } else if ws_len > 0 && !after_cmd.starts_with('{') {
                                // consume trailing whitespace after control word (TeX rule)
                                out.push(' ');
                                consumed += ws_len;
                            }
                        } else if is_wrapper_macro(cmd) {
                            after_cmd = &after_cmd[ws_len..];
                            if after_cmd.starts_with('{') {
                                if let Some(rel_close) = find_matching_brace(after_cmd) {
                                    let before_arg1 = out.len();
                                    let inner = &after_cmd[1..rel_close];
                                    unescape_latex_inner(
                                        inner,
                                        preserve_tilde,
                                        depth + 1,
                                        out,
                                        protected,
                                    );
                                    consumed += ws_len + rel_close + 1;
                                    if cmd == "href" {
                                        let tail = &after_cmd[rel_close + 1..];
                                        let tail_ws = tail.len() - tail.trim_start().len();
                                        let tail_trim = &tail[tail_ws..];
                                        if tail_trim.starts_with('{') {
                                            if let Some(c2) = find_matching_brace(tail_trim) {
                                                // Replace URL with link label while preserving preceding text
                                                out.truncate(before_arg1);
                                                unescape_latex_inner(
                                                    &tail_trim[1..c2],
                                                    preserve_tilde,
                                                    depth + 1,
                                                    out,
                                                    protected,
                                                );
                                                consumed += tail_ws + c2 + 1;
                                            }
                                        }
                                    }
                                } else {
                                    out.push_str(cmd);
                                }
                            } else {
                                out.push_str(cmd);
                            }
                        } else {
                            // Unknown macro: unwrap braced arg if present, else emit command text.
                            let trimmed = &after_cmd[ws_len..];
                            if trimmed.starts_with('{') {
                                if let Some(rel_close) = find_matching_brace(trimmed) {
                                    unescape_latex_inner(
                                        &trimmed[1..rel_close],
                                        preserve_tilde,
                                        depth + 1,
                                        out,
                                        protected,
                                    );
                                    consumed += ws_len + rel_close + 1;
                                } else {
                                    out.push_str(cmd);
                                }
                            } else {
                                out.push_str(cmd);
                            }
                        }
                        i += 1 + consumed;
                    }
                    other => {
                        out.push(other);
                        i += 1 + other.len_utf8();
                    }
                }
            }
            _ => {
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
}

fn is_unicode_hex_escape(rest_after_backslash: &str) -> bool {
    let Some(after_u) = rest_after_backslash.strip_prefix('u') else {
        return false;
    };
    if let Some(after_brace) = after_u.strip_prefix('{') {
        if let Some(end) = after_brace.find('}') {
            let hex = &after_brace[..end];
            return (2..=6).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit());
        }
        return false;
    }
    after_u
        .as_bytes()
        .get(..4)
        .is_some_and(|b| b.iter().all(u8::is_ascii_hexdigit))
}

fn is_alpha_accent_cmd(c: char, after_c: &str) -> bool {
    if !matches!(c, 'u' | 'v' | 'H' | 'c' | 'k' | 'r' | 'd' | 'b') {
        return false;
    }
    match after_c.chars().next() {
        None => false,
        Some(n) => !n.is_ascii_alphabetic(),
    }
}

fn apply_latex_accent(cmd: char, after_cmd: &str) -> (String, usize) {
    let trimmed = after_cmd.trim_start();
    let ws = after_cmd.len() - trimmed.len();
    if trimmed.is_empty() {
        return (standalone_accent(cmd).to_string(), 0);
    }
    if trimmed.starts_with('{') {
        if let Some(rel_close) = find_matching_brace(trimmed) {
            let inner = trimmed[1..rel_close].trim();
            if inner.is_empty() {
                return (standalone_accent(cmd).to_string(), ws + rel_close + 1);
            }
            let base_ch = match inner {
                "\\i" | "i" => 'i',
                "\\j" | "j" => 'j',
                _ => {
                    let unesc = unescape_latex(inner);
                    unesc.chars().next().unwrap_or(' ')
                }
            };
            return (compose_accent(cmd, base_ch), ws + rel_close + 1);
        }
    }
    if let Some(after_i) = trimmed.strip_prefix("\\i") {
        if !after_i
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return (compose_accent(cmd, 'i'), ws + 2);
        }
    }
    if let Some(after_j) = trimmed.strip_prefix("\\j") {
        if !after_j
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return (compose_accent(cmd, 'j'), ws + 2);
        }
    }
    let Some(ch) = trimmed.chars().next() else {
        return (standalone_accent(cmd).to_string(), ws);
    };
    (compose_accent(cmd, ch), ws + ch.len_utf8())
}

fn standalone_accent(cmd: char) -> &'static str {
    match cmd {
        '~' => "~",
        '^' => "^",
        '\'' => "´",
        '`' => "`",
        '"' => "¨",
        '=' => "¯",
        '.' => "˙",
        _ => "",
    }
}

fn compose_accent(cmd: char, base: char) -> String {
    let precomposed = match (cmd, base) {
        ('\'', 'a') => Some('á'),
        ('\'', 'e') => Some('é'),
        ('\'', 'i') => Some('í'),
        ('\'', 'o') => Some('ó'),
        ('\'', 'u') => Some('ú'),
        ('\'', 'y') => Some('ý'),
        ('\'', 'c') => Some('ć'),
        ('\'', 'n') => Some('ń'),
        ('\'', 'r') => Some('ŕ'),
        ('\'', 's') => Some('ś'),
        ('\'', 'z') => Some('ź'),
        ('\'', 'A') => Some('Á'),
        ('\'', 'E') => Some('É'),
        ('\'', 'I') => Some('Í'),
        ('\'', 'O') => Some('Ó'),
        ('\'', 'U') => Some('Ú'),
        ('\'', 'Y') => Some('Ý'),
        ('\'', 'C') => Some('Ć'),
        ('\'', 'N') => Some('Ń'),
        ('\'', 'R') => Some('Ŕ'),
        ('\'', 'S') => Some('Ś'),
        ('\'', 'Z') => Some('Ź'),
        ('`', 'a') => Some('à'),
        ('`', 'e') => Some('è'),
        ('`', 'i') => Some('ì'),
        ('`', 'o') => Some('ò'),
        ('`', 'u') => Some('ù'),
        ('`', 'A') => Some('À'),
        ('`', 'E') => Some('È'),
        ('`', 'I') => Some('Ì'),
        ('`', 'O') => Some('Ò'),
        ('`', 'U') => Some('Ù'),
        ('^', 'a') => Some('â'),
        ('^', 'e') => Some('ê'),
        ('^', 'i') => Some('î'),
        ('^', 'o') => Some('ô'),
        ('^', 'u') => Some('û'),
        ('^', 'A') => Some('Â'),
        ('^', 'E') => Some('Ê'),
        ('^', 'I') => Some('Î'),
        ('^', 'O') => Some('Ô'),
        ('^', 'U') => Some('Û'),
        ('"', 'a') => Some('ä'),
        ('"', 'e') => Some('ë'),
        ('"', 'i') => Some('ï'),
        ('"', 'o') => Some('ö'),
        ('"', 'u') => Some('ü'),
        ('"', 'y') => Some('ÿ'),
        ('"', 'A') => Some('Ä'),
        ('"', 'E') => Some('Ë'),
        ('"', 'I') => Some('Ï'),
        ('"', 'O') => Some('Ö'),
        ('"', 'U') => Some('Ü'),
        ('"', 'Y') => Some('Ÿ'),
        ('~', 'a') => Some('ã'),
        ('~', 'n') => Some('ñ'),
        ('~', 'o') => Some('õ'),
        ('~', 'A') => Some('Ã'),
        ('~', 'N') => Some('Ñ'),
        ('~', 'O') => Some('Õ'),
        ('=', 'a') => Some('ā'),
        ('=', 'e') => Some('ē'),
        ('=', 'i') => Some('ī'),
        ('=', 'o') => Some('ō'),
        ('=', 'u') => Some('ū'),
        ('=', 'A') => Some('Ā'),
        ('=', 'E') => Some('Ē'),
        ('=', 'I') => Some('Ī'),
        ('=', 'O') => Some('Ō'),
        ('=', 'U') => Some('Ū'),
        ('.', 'c') => Some('ċ'),
        ('.', 'e') => Some('ė'),
        ('.', 'g') => Some('ġ'),
        ('.', 'z') => Some('ż'),
        ('.', 'C') => Some('Ċ'),
        ('.', 'E') => Some('Ė'),
        ('.', 'G') => Some('Ġ'),
        ('.', 'I') => Some('İ'),
        ('.', 'Z') => Some('Ż'),
        ('u', 'a') => Some('ă'),
        ('u', 'g') => Some('ğ'),
        ('u', 'A') => Some('Ă'),
        ('u', 'G') => Some('Ğ'),
        ('v', 'c') => Some('č'),
        ('v', 'd') => Some('ď'),
        ('v', 'e') => Some('ě'),
        ('v', 'n') => Some('ň'),
        ('v', 'r') => Some('ř'),
        ('v', 's') => Some('š'),
        ('v', 't') => Some('ť'),
        ('v', 'z') => Some('ž'),
        ('v', 'C') => Some('Č'),
        ('v', 'D') => Some('Ď'),
        ('v', 'E') => Some('Ě'),
        ('v', 'N') => Some('Ň'),
        ('v', 'R') => Some('Ř'),
        ('v', 'S') => Some('Š'),
        ('v', 'T') => Some('Ť'),
        ('v', 'Z') => Some('Ž'),
        ('H', 'o') => Some('ő'),
        ('H', 'u') => Some('ű'),
        ('H', 'O') => Some('Ő'),
        ('H', 'U') => Some('Ű'),
        ('c', 'c') => Some('ç'),
        ('c', 's') => Some('ş'),
        ('c', 't') => Some('ţ'),
        ('c', 'C') => Some('Ç'),
        ('c', 'S') => Some('Ş'),
        ('c', 'T') => Some('Ţ'),
        ('k', 'a') => Some('ą'),
        ('k', 'e') => Some('ę'),
        ('k', 'A') => Some('Ą'),
        ('k', 'E') => Some('Ę'),
        ('r', 'a') => Some('å'),
        ('r', 'u') => Some('ů'),
        ('r', 'A') => Some('Å'),
        ('r', 'U') => Some('Ů'),
        ('d', 'a') => Some('ạ'),
        ('d', 'e') => Some('ẹ'),
        ('d', 'i') => Some('ị'),
        ('d', 'o') => Some('ọ'),
        ('d', 'u') => Some('ụ'),
        _ => None,
    };
    if let Some(ch) = precomposed {
        return ch.to_string();
    }
    let combining = match cmd {
        '\'' => Some('\u{0301}'),
        '`' => Some('\u{0300}'),
        '^' => Some('\u{0302}'),
        '"' => Some('\u{0308}'),
        '~' => Some('\u{0303}'),
        '=' => Some('\u{0304}'),
        '.' => Some('\u{0307}'),
        'u' => Some('\u{0306}'),
        'v' => Some('\u{030C}'),
        'H' => Some('\u{030B}'),
        'c' => Some('\u{0327}'),
        'k' => Some('\u{0328}'),
        'r' => Some('\u{030A}'),
        'd' => Some('\u{0323}'),
        'b' => Some('\u{0331}'),
        _ => None,
    };
    match combining {
        Some(m) => format!("{base}{m}"),
        None => base.to_string(),
    }
}

fn lookup_latex_macro(cmd: &str) -> Option<&'static str> {
    match cmd {
        "aa" => Some("å"),
        "AA" => Some("Å"),
        "ae" => Some("æ"),
        "AE" => Some("Æ"),
        "oe" => Some("œ"),
        "OE" => Some("Œ"),
        "o" => Some("ø"),
        "O" => Some("Ø"),
        "ss" => Some("ß"),
        "SS" => Some("ẞ"),
        "l" => Some("ł"),
        "L" => Some("Ł"),
        "i" => Some("ı"),
        "j" => Some("ȷ"),
        "dh" => Some("ð"),
        "DH" => Some("Ð"),
        "th" => Some("þ"),
        "TH" => Some("Þ"),
        "ng" => Some("ŋ"),
        "NG" => Some("Ŋ"),
        "textbackslash" => Some("\\"),
        "textasciitilde" => Some("~"),
        "textasciicircum" => Some("^"),
        "textendash" => Some("–"),
        "textemdash" => Some("—"),
        "textquoteleft" => Some("‘"),
        "textquoteright" => Some("’"),
        "textquotedblleft" => Some("“"),
        "textquotedblright" => Some("”"),
        "guillemotleft" => Some("«"),
        "guillemotright" => Some("»"),
        "dag" => Some("†"),
        "ddag" => Some("‡"),
        "S" => Some("§"),
        "P" => Some("¶"),
        "copyright" => Some("©"),
        "textregistered" => Some("®"),
        "texttrademark" => Some("™"),
        "textdegree" | "deg" => Some("°"),
        "pm" => Some("±"),
        "times" => Some("×"),
        "div" => Some("÷"),
        "le" | "leq" => Some("≤"),
        "ge" | "geq" => Some("≥"),
        "neq" => Some("≠"),
        "approx" => Some("≈"),
        "sim" => Some("~"),
        "cdot" => Some("·"),
        "ldots" | "dots" => Some("…"),
        "space" | "nbsp" => Some(" "),
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" => Some("θ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "pi" => Some("π"),
        "rho" => Some("ρ"),
        "sigma" => Some("σ"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Theta" => Some("Θ"),
        "Lambda" => Some("Λ"),
        "Xi" => Some("Ξ"),
        "Pi" => Some("Π"),
        "Sigma" => Some("Σ"),
        "Upsilon" => Some("Υ"),
        "Phi" => Some("Φ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),
        _ => None,
    }
}

fn is_wrapper_macro(cmd: &str) -> bool {
    matches!(
        cmd,
        "emph"
            | "textit"
            | "textbf"
            | "textrm"
            | "textsf"
            | "texttt"
            | "textsc"
            | "textup"
            | "textsl"
            | "text"
            | "mbox"
            | "enquote"
            | "url"
            | "href"
    )
}

fn looks_like_arxiv_id(raw: &str) -> bool {
    let t = raw.trim();
    if t.len() >= 9 {
        let bytes = t.as_bytes();
        if bytes[0..4].iter().all(|b| b.is_ascii_digit()) && bytes[4] == b'.' {
            return true;
        }
    }
    t.contains('/') && t.chars().any(|c| c.is_ascii_digit())
}

fn parse_date_to_csl_value(raw: &str) -> Option<Value> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let primary = t.split('/').next().unwrap_or(t).trim();
    let segs: Vec<&str> = primary.split('-').collect();
    if !segs.is_empty() && segs[0].len() == 4 {
        if let Ok(y) = segs[0].parse::<i64>() {
            if (1000..=2100).contains(&y) {
                let mut parts = vec![y];
                if let Some(m_str) = segs.get(1) {
                    if let Ok(m) = m_str.trim().parse::<i64>() {
                        if (1..=12).contains(&m) {
                            parts.push(m);
                            if let Some(d_str) = segs.get(2) {
                                let d_clean: String =
                                    d_str.chars().take_while(|c| c.is_ascii_digit()).collect();
                                if let Ok(d) = d_clean.parse::<i64>() {
                                    if (1..=31).contains(&d) {
                                        parts.push(d);
                                    }
                                }
                            }
                        }
                    }
                }
                return Some(json!({ "date-parts": [parts] }));
            }
        }
    }
    if let Some(yr) = extract_year(t).and_then(|s| s.parse::<i64>().ok()) {
        return Some(json!({ "date-parts": [[yr]] }));
    }
    Some(json!({ "literal": t }))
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
                if (1000..=2100).contains(&y) {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn bibtex_type_to_csl(ty: &str) -> &'static str {
    match ty {
        "article" | "periodical" => "article-journal",
        "book" | "collection" | "proceedings" | "mvbook" | "mvcollection" | "mvproceedings" => {
            "book"
        }
        "incollection" | "inbook" | "suppbook" | "suppcollection" => "chapter",
        "inproceedings" | "conference" => "paper-conference",
        "thesis" | "phdthesis" | "mastersthesis" => "thesis",
        "report" | "techreport" | "manual" | "booklet" => "report",
        "dataset" => "dataset",
        "software" => "software",
        "unpublished" => "manuscript",
        "patent" => "patent",
        "misc" | "online" | "electronic" | "www" => "webpage",
        _ => "article-journal",
    }
}

fn csl_type_to_biblatex(csl: &Map<String, Value>) -> &'static str {
    if let Some(raw_bt) = csl.get("_bibtex_type").and_then(|v| v.as_str()) {
        match raw_bt {
            "phdthesis" => return "phdthesis",
            "mastersthesis" => return "mastersthesis",
            "thesis" => return "thesis",
            "techreport" => return "techreport",
            "report" => return "report",
            "dataset" => return "dataset",
            "software" => return "software",
            _ => {}
        }
    }
    match csl
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("article-journal")
        .trim()
    {
        "article-journal" | "article" | "article-magazine" | "article-newspaper" => "article",
        "book" => "book",
        "chapter" => "incollection",
        "paper-conference" => "inproceedings",
        "thesis" => "thesis",
        "report" => "report",
        "dataset" => "dataset",
        "software" => "software",
        "manuscript" => "unpublished",
        "patent" => "patent",
        "webpage" | "post-weblog" => "online",
        _ => "article",
    }
}

fn format_csl_people_bibtex(csl: &Map<String, Value>, field: &str) -> Option<String> {
    let arr = csl.get(field)?.as_array()?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(|p| {
            let fam = p
                .get("family")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let ndp = p
                .get("non-dropping-particle")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let giv = p
                .get("given")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let sfx = p
                .get("suffix")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match fam {
                Some(f) => {
                    let full_fam = match ndp {
                        Some(p_str) => format!("{p_str} {f}"),
                        None => f.to_string(),
                    };
                    match (sfx, giv) {
                        (Some(s), Some(g)) => Some(format!("{full_fam}, {s}, {g}")),
                        (Some(s), None) => Some(format!("{full_fam}, {s},")),
                        (None, Some(g)) => Some(format!("{full_fam}, {g}")),
                        (None, None) => Some(full_fam),
                    }
                }
                None => p
                    .get("literal")
                    .or_else(|| p.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let escaped = s.replace('{', r"\{").replace('}', r"\}");
                        format!("{{{escaped}}}")
                    }),
            }
        })
        .collect();
    if list.is_empty() {
        None
    } else {
        Some(list.join(" and "))
    }
}

fn format_csl_date_iso(val: &Value) -> Option<String> {
    if let Some(parts) = val
        .get("date-parts")
        .and_then(|v| v.as_array())
        .and_then(|outer| outer.first())
        .and_then(|inner| inner.as_array())
    {
        let nums: Vec<String> = parts
            .iter()
            .filter_map(|p| match p {
                Value::Number(n) => Some(n.to_string()),
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                _ => None,
            })
            .collect();
        return match nums.len() {
            0 => None,
            1 => Some(nums[0].clone()),
            2 => Some(format!("{}-{:0>2}", nums[0], nums[1])),
            _ => Some(format!("{}-{:0>2}-{:0>2}", nums[0], nums[1], nums[2])),
        };
    }
    val.get("literal")
        .or_else(|| val.get("raw"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn escape_bibtex_text(s: &str, escape_braces: bool) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '&' | '%' | '$' | '#' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            '{' | '}' if escape_braces => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn format_bibtex_title_with_case_protection(title: &str, protected_tokens: &[String]) -> String {
    let mut result = escape_bibtex_text(title, true);

    // 1. Re-apply explicit case-protected phrases recorded on parse (longest first).
    let mut sorted_tokens: Vec<String> = protected_tokens
        .iter()
        .map(|t| escape_bibtex_text(t, true))
        .filter(|t| !t.is_empty())
        .collect();
    sorted_tokens.sort_by_key(|t| std::cmp::Reverse(t.len()));
    for tok in sorted_tokens {
        result = wrap_token_if_unbraced(&result, &tok);
    }

    // 2. Also auto-protect uppercase acronyms / mixed-case tokens (e.g. DNA, CO2, LaTeX, pH).
    let mut final_out = result.clone();
    for w in result.split_whitespace() {
        let trimmed = w.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '(' | ')'));
        if !trimmed.is_empty()
            && !trimmed.contains('{')
            && !trimmed.contains('}')
            && needs_case_protection(trimmed)
        {
            final_out = wrap_token_if_unbraced(&final_out, trimmed);
        }
    }
    final_out
}

fn needs_case_protection(tok: &str) -> bool {
    let upper_count = tok.chars().filter(|c| c.is_ascii_uppercase()).count();
    let has_internal_upper = tok.chars().skip(1).any(|c| c.is_ascii_uppercase());
    upper_count >= 2 || has_internal_upper
}

fn wrap_token_if_unbraced(haystack: &str, tok: &str) -> String {
    if tok.is_empty() {
        return haystack.to_string();
    }
    let mut out = String::with_capacity(haystack.len() + 4);
    let mut i = 0usize;
    let mut depth = 0usize;
    let bytes = haystack.as_bytes();
    while i < haystack.len() {
        if bytes[i] == b'\\' && i + 1 < haystack.len() {
            let adv = haystack[i + 1..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&haystack[i..i + 1 + adv]);
            i += 1 + adv;
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
            out.push('{');
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            depth = depth.saturating_sub(1);
            out.push('}');
            i += 1;
            continue;
        }
        if depth == 0 && haystack[i..].starts_with(tok) {
            let before_ok = i == 0
                || !haystack[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric());
            let after_idx = i + tok.len();
            let after_ok = after_idx == haystack.len()
                || !haystack[after_idx..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric());
            if before_ok && after_ok {
                out.push('{');
                out.push_str(tok);
                out.push('}');
                i += tok.len();
                continue;
            }
        }
        let Some(ch) = haystack[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Serializes a single [`BibEntry`] to a BibLaTeX/BibTeX entry string, preserving
/// BibLaTeX fields (`journaltitle`, `location`, `date`, `editor`, `translator`, `edition`,
/// `eprint`, `eprinttype`, `isbn`, `issn`, `urldate`) and case-protected tokens.
pub fn entry_to_bibtex(entry: &BibEntry) -> String {
    let empty_map = Map::new();
    let csl = entry.csl_json.as_object().unwrap_or(&empty_map);
    let bib_type = csl_type_to_biblatex(csl);
    let mut fields: Vec<(&str, String)> = Vec::new();

    if let Some(authors) = format_csl_people_bibtex(csl, "author") {
        fields.push(("author", escape_bibtex_text(&authors, false)));
    } else if !entry.first_author.trim().is_empty() && entry.first_author != "Unknown" {
        fields.push(("author", escape_bibtex_text(&entry.first_author, false)));
    }
    if let Some(editors) = format_csl_people_bibtex(csl, "editor") {
        fields.push(("editor", escape_bibtex_text(&editors, false)));
    }
    if let Some(translators) = format_csl_people_bibtex(csl, "translator") {
        fields.push(("translator", escape_bibtex_text(&translators, false)));
    }

    let protected_tokens: Vec<String> = csl
        .get("_case_protected_tokens")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let title = if !entry.title.trim().is_empty() {
        entry.title.trim()
    } else {
        csl.get("title").and_then(|v| v.as_str()).unwrap_or("")
    };
    if !title.is_empty() {
        fields.push((
            "title",
            format_bibtex_title_with_case_protection(title, &protected_tokens),
        ));
    }

    let csl_type = csl
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("article-journal");
    if let Some(container) = csl
        .get("container-title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fname = if matches!(csl_type, "paper-conference" | "chapter") {
            "booktitle"
        } else {
            "journaltitle"
        };
        fields.push((fname, escape_bibtex_text(container, false)));
    }
    if let Some(sj) = csl
        .get("container-title-short")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        fields.push(("shortjournal", escape_bibtex_text(sj, false)));
    }

    if let Some(date_iso) = csl.get("issued").and_then(format_csl_date_iso) {
        if date_iso.contains('-') {
            fields.push(("date", date_iso));
        } else {
            fields.push(("year", date_iso));
        }
    } else if !entry.year.trim().is_empty() {
        fields.push(("year", entry.year.trim().to_string()));
    }

    for (csl_key, bib_key) in [
        ("volume", "volume"),
        ("issue", "number"),
        ("page", "pages"),
        ("edition", "edition"),
        ("publisher", "publisher"),
        ("publisher-place", "location"),
        ("ISBN", "isbn"),
        ("ISSN", "issn"),
        ("DOI", "doi"),
        ("URL", "url"),
        ("eprint", "eprint"),
        ("eprinttype", "eprinttype"),
        ("genre", "type"),
    ] {
        if let Some(val) = csl.get(csl_key).and_then(|v| match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }) {
            let clean = if matches!(bib_key, "url" | "doi" | "eprint" | "isbn" | "issn") {
                val
            } else {
                escape_bibtex_text(&val, false)
            };
            fields.push((bib_key, clean));
        }
    }
    if !csl.contains_key("eprint") {
        if let Some(arxiv) = csl
            .get("arXiv")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(("eprint", arxiv.to_string()));
            fields.push(("eprinttype", "arxiv".to_string()));
        }
    }
    if let Some(urldate) = csl.get("accessed").and_then(format_csl_date_iso) {
        fields.push(("urldate", urldate));
    }

    let mut out = format!("@{bib_type}{{{},\n", entry.key);
    for (idx, (fname, val)) in fields.iter().enumerate() {
        let comma = if idx + 1 < fields.len() { "," } else { "" };
        out.push_str(&format!("  {fname} = {{{val}}}{comma}\n"));
    }
    out.push_str("}\n");
    out
}

/// Serializes a slice of [`BibEntry`] records into a BibLaTeX/BibTeX `.bib` document.
pub fn export_bibtex(entries: &[BibEntry]) -> String {
    let mut out = String::new();
    for (idx, e) in entries.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&entry_to_bibtex(e));
    }
    out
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

        // Unescaped LaTeX umlaut + percent in Mueller2024 should now match Müller Nature 2024
        let mueller_nature = bib_backend.search_entries("Müller Nature 2024", 10);
        assert_eq!(mueller_nature.len(), 1);
        assert_eq!(mueller_nature[0].key, "Mueller2024");
        assert_eq!(mueller_nature[0].first_author, "Müller");
        assert_eq!(mueller_nature[0].title, "50%_growth in climate models");

        // Non-matching multi-token AND must return empty
        assert!(
            bib_backend
                .search_entries("Müller Lancet 2024", 10)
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
    }

    #[test]
    fn parses_and_roundtrips_biblatex_fields_and_entry_types() {
        let biblatex = r#"
@thesis{Chen2024Thesis,
  author = {Chen, Wei},
  title = {Boundary Layer Dynamics in {CMIP6} Models},
  type = {phdthesis},
  institution = {Ocean University},
  location = {Qingdao},
  date = {2024-06-15},
  urldate = {2025-01-10},
  isbn = {978-0-12-345678-9},
  url = {https://example.org/thesis}
}

@report{Who2023Report,
  editor = {Garcia, Maria and Doe, Jane},
  translator = {Li, Ming},
  title = {Global Climate Indicators},
  institution = {World Meteorological Body},
  location = {Geneva},
  date = {2023-11},
  edition = {2nd},
  issn = {1234-5678}
}

@dataset{Data2025,
  author = {Patel, Priya},
  title = {Hourly {SST} Reanalysis},
  date = {2025},
  eprint = {2501.01234},
  eprinttype = {arxiv},
  doi = {10.5281/zenodo.123456}
}

@software{Tool2026,
  author = {O'Connor, Liam},
  title = {Fast {OOXML} Span Engine},
  journaltitle = {Journal of Open Research Software},
  date = {2026-02-01},
  urldate = {2026-03-01},
  url = {https://example.org/tool}
}
"#;
        let entries = parse_bibtex(biblatex).unwrap();
        assert_eq!(entries.len(), 4);

        let t = &entries[0];
        assert_eq!(t.csl_json["type"], "thesis");
        assert_eq!(t.csl_json["genre"], "phdthesis");
        assert_eq!(t.csl_json["publisher"], "Ocean University");
        assert_eq!(t.csl_json["publisher-place"], "Qingdao");
        assert_eq!(t.csl_json["ISBN"], "978-0-12-345678-9");
        assert_eq!(t.csl_json["issued"]["date-parts"], json!([[2024, 6, 15]]));
        assert_eq!(t.csl_json["accessed"]["date-parts"], json!([[2025, 1, 10]]));

        let r = &entries[1];
        assert_eq!(r.csl_json["type"], "report");
        assert_eq!(r.first_author, "Garcia");
        assert_eq!(r.csl_json["editor"].as_array().unwrap().len(), 2);
        assert_eq!(r.csl_json["translator"][0]["family"], "Li");
        assert_eq!(r.csl_json["edition"], "2nd");
        assert_eq!(r.csl_json["ISSN"], "1234-5678");
        assert_eq!(r.csl_json["publisher-place"], "Geneva");
        assert_eq!(r.csl_json["issued"]["date-parts"], json!([[2023, 11]]));

        let d = &entries[2];
        assert_eq!(d.csl_json["type"], "dataset");
        assert_eq!(d.csl_json["eprint"], "2501.01234");
        assert_eq!(d.csl_json["eprinttype"], "arxiv");
        assert_eq!(d.csl_json["arXiv"], "2501.01234");

        let s = &entries[3];
        assert_eq!(s.csl_json["type"], "software");
        assert_eq!(
            s.csl_json["container-title"],
            "Journal of Open Research Software"
        );
        assert_eq!(s.csl_json["issued"]["date-parts"], json!([[2026, 2, 1]]));
        assert_eq!(s.csl_json["accessed"]["date-parts"], json!([[2026, 3, 1]]));

        // Round-trip export and re-parse
        let exported = export_bibtex(&entries);
        assert!(exported.contains("@thesis{Chen2024Thesis,"));
        assert!(exported.contains("@report{Who2023Report,"));
        assert!(exported.contains("@dataset{Data2025,"));
        assert!(exported.contains("@software{Tool2026,"));
        assert!(exported.contains("journaltitle = {Journal of Open Research Software}"));
        assert!(exported.contains("location = {Qingdao}"));
        assert!(exported.contains("urldate = {2025-01-10}"));
        assert!(exported.contains("{CMIP6}"));
        assert!(exported.contains("{SST}"));
        assert!(exported.contains("{OOXML}"));

        let reparsed = parse_bibtex(&exported).unwrap();
        assert_eq!(reparsed.len(), 4);
        assert_eq!(reparsed[0].csl_json["publisher-place"], "Qingdao");
        assert_eq!(reparsed[1].csl_json["edition"], "2nd");
        assert_eq!(reparsed[2].csl_json["arXiv"], "2501.01234");
        assert_eq!(
            reparsed[3].csl_json["container-title"],
            "Journal of Open Research Software"
        );
    }

    #[test]
    fn unescapes_nested_latex_braces_accents_and_preserves_case_tokens_on_roundtrip() {
        let bib = r#"
@article{Accents2025,
  author = {Schr\"odinger, Erwin and Garc{\'\i}a, Ana and {\O}stergaard, Bo},
  title = {Effects of {DNA} and {CO2} on {\'e}tude, {\u00e9}lan, M{\"o}bius, R\&D, and 50\% {\emph{Yield}}},
  journaltitle = {Proc. {IEEE} Trans.},
  date = {2025-04-01}
}
"#;
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.first_author, "Schrödinger");
        assert_eq!(e.csl_json["author"][1]["family"], "García");
        assert_eq!(e.csl_json["author"][2]["family"], "Østergaard");
        assert_eq!(
            e.title,
            "Effects of DNA and CO2 on étude, élan, Möbius, R&D, and 50% Yield"
        );
        assert_eq!(e.csl_json["container-title"], "Proc. IEEE Trans.");

        let exported = entry_to_bibtex(e);
        assert!(exported.contains("{DNA}"));
        assert!(exported.contains("{CO2}"));
        assert!(exported.contains(r"R\&D"));
        assert!(exported.contains(r"50\%"));

        let reparsed = parse_bibtex(&exported).unwrap();
        assert_eq!(reparsed[0].title, e.title);
        assert_eq!(reparsed[0].first_author, "Schrödinger");
    }

    #[test]
    fn parses_pre_1800_years_in_bibtex_and_csl_dates() {
        let bib = r#"
@book{Newton1687,
  author = {Newton, Isaac},
  title = {Philosophiae Naturalis Principia Mathematica},
  date = {1687-07-05}
}
@book{Linnaeus1735,
  author = {Linnaeus, Carl},
  title = {Systema Naturae},
  year = {1735}
}
"#;
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].year, "1687");
        assert_eq!(
            entries[0].csl_json["issued"]["date-parts"],
            json!([[1687, 7, 5]])
        );
        assert_eq!(entries[1].year, "1735");
        assert_eq!(entries[1].csl_json["issued"]["date-parts"], json!([[1735]]));

        assert_eq!(extract_year("1000"), Some("1000".to_string()));
        assert_eq!(extract_year("0999"), None);
        assert_eq!(extract_year("2101"), None);
    }

    #[test]
    fn unescapes_utf8_unicode_escape_href_and_parses_multiline_and_corporate_bibtex_authors() {
        // \u followed by non-ASCII UTF-8 must not panic
        let u_cjk = unescape_latex(r"\u中文");
        assert!(!u_cjk.is_empty());

        // \href preserves preceding text
        assert_eq!(
            unescape_latex(r"See \href{https://example.com}{Appendix A} for details"),
            "See Appendix A for details"
        );

        let bib = r#"
@article{MultiLine2025,
  author = {Smith, Alice and
  Jones, Bob},
  title = {Multi-line Author Separator},
  year = {2025}
}
@report{Who2024,
  author = {{World Health Organization}},
  title = {Global Health Report},
  year = {2024}
}
@report{Fao2024,
  author = {{Food and Agriculture Organization}},
  title = {World Food Outlook},
  year = {2024}
}
"#;
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries.len(), 3);

        assert_eq!(
            entries[0].csl_json["author"],
            json!([
                { "family": "Smith", "given": "Alice" },
                { "family": "Jones", "given": "Bob" }
            ])
        );
        assert_eq!(entries[0].first_author, "Smith");

        assert_eq!(
            entries[1].csl_json["author"],
            json!([{ "literal": "World Health Organization" }])
        );
        assert_eq!(entries[1].first_author, "World Health Organization");

        assert_eq!(
            entries[2].csl_json["author"],
            json!([{ "literal": "Food and Agriculture Organization" }])
        );
        assert_eq!(entries[2].first_author, "Food and Agriculture Organization");
    }

    #[test]
    fn round_trips_three_part_bibtex_and_ris_author_suffixes_and_particles() {
        let bib = r#"
@article{Lee2024,
  author = {Lee, III, Robert B. and van Beethoven, Jr., Ludwig},
  title = {Suffixes and Particles},
  year = {2024}
}
"#;
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].csl_json["author"],
            json!([
                { "family": "Lee", "given": "Robert B.", "suffix": "III" },
                { "family": "Beethoven", "given": "Ludwig", "non-dropping-particle": "van", "suffix": "Jr." }
            ])
        );
        let exported = entry_to_bibtex(&entries[0]);
        assert!(exported.contains("Lee, III, Robert B. and van Beethoven, Jr., Ludwig"));
        let reparsed = parse_bibtex(&exported).unwrap();
        assert_eq!(
            reparsed[0].csl_json["author"],
            entries[0].csl_json["author"]
        );

        let ris = "TY  - JOUR\nAU  - Lee, Robert B., III\nTI  - RIS Suffix\nPY  - 2024\nER  - \n";
        let ris_entries = parse_ris(ris).unwrap();
        assert_eq!(
            ris_entries[0].csl_json["author"],
            json!([{ "family": "Lee", "given": "Robert B.", "suffix": "III" }])
        );
    }

    #[test]
    fn bib_backend_open_directory_prefers_bib_over_ris_and_keeps_unique_ris_json() {
        let dir = crate::TempDirGuard::create_unique("wordx_bib_dir");
        let root = dir.path();

        // Paired .bib + .ris sharing key "Chen2024": .bib MUST win.
        std::fs::write(
            root.join("Chen_2024.bib"),
            r#"@article{Chen2024,
  author = {Chen, Wei},
  title = {Preferred BibTeX Title},
  journal = {Nature Climate Change},
  year = {2024},
  doi = {10.1038/s41558-024-0001-0}
}
"#,
        )
        .unwrap();
        std::fs::write(
            root.join("Chen_2024.ris"),
            "TY  - JOUR\nID  - Chen2024\nAU  - Chen, Wei\nTI  - Duplicate RIS Title That Must Be Skipped\nPY  - 2024\nER  - \n\nTY  - JOUR\nID  - Li2023\nAU  - Li, Ming\nTI  - Unique RIS Entry\nPY  - 2023\nER  - \n",
        )
        .unwrap();
        std::fs::write(
            root.join("extra.json"),
            serde_json::json!([
                {
                    "id": "Wang2025",
                    "citation-key": "Wang2025",
                    "type": "article-journal",
                    "title": "Unique JSON Entry",
                    "author": [{"family": "Wang", "given": "Lin"}],
                    "issued": {"date-parts": [[2025]]}
                },
                {
                    "id": "Chen2024",
                    "citation-key": "Chen2024",
                    "type": "article-journal",
                    "title": "Duplicate JSON Title"
                }
            ])
            .to_string(),
        )
        .unwrap();

        // Hidden file and non-bib file and subdirectory MUST be ignored.
        std::fs::write(
            root.join(".hidden.bib"),
            "@article{Hidden2024, author={Ghost}, title={Hidden}, year={2024}}\n",
        )
        .unwrap();
        std::fs::write(root.join("notes.txt"), "not a bib file").unwrap();
        let sub = root.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join("nested.bib"),
            "@article{Nested2024, author={Sub}, title={Nested}, year={2024}}\n",
        )
        .unwrap();

        let backend = BibFileBackend::open(root).unwrap();
        let keys: Vec<&str> = backend.entries().iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["Chen2024", "Wang2025", "Li2023"]);

        let chen = backend.get_by_keys(&["Chen2024"]).unwrap();
        assert_eq!(chen[0].title, "Preferred BibTeX Title");
        assert!(backend.get_by_keys(&["Hidden2024"]).is_err());
        assert!(backend.get_by_keys(&["Nested2024"]).is_err());
    }
}
