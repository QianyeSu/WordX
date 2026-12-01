use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use wordx_span::{DocumentIndex, PatchSet, RunBuilder, RunStyle};

use crate::CiteError;
use crate::bib_sync::extract_field_run_style;
use crate::detect::{CitationKind, classify_instr};

/// Full `<record>` bibliographic metadata embedded inside an EndNote `ADDIN EN.CITE` `<Cite>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndNoteRecord {
    pub rec_number: Option<String>,
    pub ref_type_code: Option<String>,
    pub ref_type_name: Option<String>,
    pub authors: Vec<String>,
    pub title: Option<String>,
    pub secondary_title: Option<String>,
    pub short_title: Option<String>,
    pub full_title: Option<String>,
    pub pages: Option<String>,
    pub volume: Option<String>,
    pub number: Option<String>,
    pub year: Option<String>,
    pub publisher: Option<String>,
    pub doi: Option<String>,
    pub url: Option<String>,
}

/// A single `<Cite>` citation entry parsed from an EndNote `ADDIN EN.CITE` field.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndNoteCiteEntry {
    pub author: Option<String>,
    pub year: Option<String>,
    pub rec_num: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub pages: Option<String>,
    pub display_text: Option<String>,
    pub exclude_author: bool,
    pub exclude_year: bool,
    pub record: Option<EndNoteRecord>,
}

/// Complete parsed contents of one EndNote `ADDIN EN.CITE` field.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndNoteFieldData {
    pub cites: Vec<EndNoteCiteEntry>,
}

/// Single EndNote field converted into a temporary marker by `unformat_endnote_citations`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnformatEndNoteItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub field_index: usize,
    pub before: String,
    pub after: String,
    pub cite_count: usize,
}

/// Summary returned by `unformat_endnote_citations` / `unformat_endnote_citations_in_parts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnformatEndNoteReport {
    pub fields_scanned: usize,
    pub fields_unformatted: usize,
    pub bib_fields_removed: usize,
    pub items: Vec<UnformatEndNoteItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl EndNoteCiteEntry {
    /// Returns the effective EndNote record number from `<RecNum>` or `<record><rec-number>`.
    pub fn effective_rec_num(&self) -> Option<&str> {
        self.rec_num
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.record
                    .as_ref()
                    .and_then(|r| r.rec_number.as_deref())
                    .filter(|s| !s.trim().is_empty())
            })
    }

    /// Formats one `<Cite>` entry as the interior of an EndNote temporary marker
    /// (e.g., `Chemke, 2020 #41`, preserving `Prefix`, `Pages`, `Suffix`, and `ExcludeAuth`).
    pub fn format_temp_segment(&self) -> String {
        let mut base = String::new();
        if let Some(ref pfx) = self.prefix {
            let t = pfx.trim();
            if !t.is_empty() {
                base.push_str(t);
                base.push('\\');
            }
        }

        let author = if self.exclude_author {
            None
        } else {
            self.author
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    self.record
                        .as_ref()
                        .and_then(|r| r.authors.first())
                        .map(|raw| split_person_name_for_csl(raw).0)
                        .filter(|s| !s.is_empty())
                })
        };

        let year = if self.exclude_year {
            None
        } else {
            self.year
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    self.record
                        .as_ref()
                        .and_then(|r| r.year.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
        };

        match (author.as_deref(), year) {
            (Some(a), Some(y)) => base.push_str(&format!("{a}, {y}")),
            (Some(a), None) => base.push_str(a),
            (None, Some(y)) => {
                if self.exclude_author {
                    base.push_str(&format!(", {y}"));
                } else {
                    base.push_str(y);
                }
            }
            (None, None) => {}
        }

        if let Some(rec) = self.effective_rec_num() {
            if !base.is_empty() && !base.ends_with('\\') {
                base.push(' ');
            }
            base.push('#');
            base.push_str(rec.trim());
        }

        if let Some(ref pg) = self.pages {
            let t = pg.trim();
            if !t.is_empty() {
                base.push('@');
                base.push_str(t);
            }
        }

        if let Some(ref sfx) = self.suffix {
            let t = sfx.trim();
            if !t.is_empty() {
                if !sfx.starts_with(char::is_whitespace) && !sfx.starts_with(',') {
                    base.push(' ');
                }
                base.push_str(t);
            }
        }

        base
    }

    /// Formats this single entry inside `{...}`.
    pub fn to_temp_marker(&self) -> String {
        format!("{{{}}}", self.format_temp_segment())
    }

    /// Converts embedded `<Cite>` + `<record>` metadata into a CSL-JSON object map
    /// suitable for bibliography export or lookup.
    pub fn to_csl_map(&self) -> Option<(Map<String, Value>, Option<String>)> {
        let rec = self.record.as_ref();
        let mut raw_authors = rec.map(|r| r.authors.clone()).unwrap_or_default();
        if raw_authors.is_empty() {
            if let Some(ref a) = self.author {
                let t = a.trim();
                if !t.is_empty() {
                    raw_authors.push(t.to_string());
                }
            }
        }
        let title = rec
            .and_then(|r| r.title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        if rec.is_none() && raw_authors.is_empty() && title.is_empty() {
            return None;
        }

        let mut csl = Map::new();
        let ref_code = rec.and_then(|r| r.ref_type_code.as_deref()).unwrap_or("");
        let ref_name = rec.and_then(|r| r.ref_type_name.as_deref()).unwrap_or("");
        csl.insert(
            "type".to_string(),
            json!(endnote_ref_type_to_csl(ref_code, ref_name)),
        );
        if !title.is_empty() {
            csl.insert("title".to_string(), json!(title));
        }

        if let Some(r) = rec {
            let container = r
                .secondary_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| r.full_title.as_deref().map(str::trim).filter(|s| !s.is_empty()));
            if let Some(c) = container {
                csl.insert("container-title".to_string(), json!(c));
            }
            if let Some(st) = r.short_title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("title-short".to_string(), json!(st));
            }
            if let Some(v) = r.volume.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("volume".to_string(), json!(v));
            }
            if let Some(num) = r.number.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("issue".to_string(), json!(num));
            }
            if let Some(pg) = r.pages.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("page".to_string(), json!(pg));
            }
            if let Some(pub_str) = r.publisher.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("publisher".to_string(), json!(pub_str));
            }
            if let Some(doi) = r.doi.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("DOI".to_string(), json!(strip_doi_prefix(doi)));
            }
            if let Some(url) = r.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                csl.insert("URL".to_string(), json!(url));
            }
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

        let year_str = rec
            .and_then(|r| r.year.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.year.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("");
        if let Some(y) = extract_4digit_year(year_str) {
            if let Ok(yn) = y.parse::<i64>() {
                csl.insert("issued".to_string(), json!({ "date-parts": [[yn]] }));
            }
        }

        let rec_num = self.effective_rec_num().map(str::to_string);
        if let Some(ref rn) = rec_num {
            csl.insert("_record_number".to_string(), json!(rn));
        }
        let source_uri = rec_num.map(|rn| format!("urn:wordx:endnote:{rn}"));
        Some((csl, source_uri))
    }
}

impl EndNoteFieldData {
    /// Formats all `<Cite>` entries in one field as a combined EndNote temporary citation
    /// `{Entry1; Entry2}`.
    pub fn to_temp_marker(&self) -> Option<String> {
        let segs: Vec<String> = self
            .cites
            .iter()
            .map(EndNoteCiteEntry::format_temp_segment)
            .filter(|s| !s.is_empty())
            .collect();
        if segs.is_empty() {
            None
        } else {
            Some(format!("{{{}}}", segs.join("; ")))
        }
    }
}

/// Parses an EndNote `ADDIN EN.CITE <EndNote>...</EndNote>` field instruction string.
pub fn parse_endnote_en_cite_xml(instr_text: &str) -> Result<EndNoteFieldData, CiteError> {
    let trimmed = instr_text.trim();
    let after_prefix = trimmed
        .strip_prefix("ADDIN EN.CITE")
        .map(str::trim)
        .unwrap_or(trimmed);
    if after_prefix.is_empty() {
        return Ok(EndNoteFieldData::default());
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
        cite_prefix: String,
        cite_suffix: String,
        cite_pages: String,
        cite_display: String,
        exclude_author: bool,
        exclude_year: bool,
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
    let mut cites = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if name == "Cite" {
                    in_cite = true;
                    cite = CiteCapture::default();
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        let val = String::from_utf8_lossy(&attr.value);
                        if k == b"ExcludeAuth" && val.trim() == "1" {
                            cite.exclude_author = true;
                        } else if k == b"ExcludeYear" && val.trim() == "1" {
                            cite.exclude_year = true;
                        }
                    }
                } else if in_cite {
                    if name == "record" {
                        cite.has_record = true;
                    } else if name == "author" && stack.iter().any(|s| s == "authors") {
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
                if in_cite && name == "author" && stack.iter().any(|s| s == "authors") {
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
                    cites.push(EndNoteCiteEntry {
                        author: non_empty(cite.cite_author),
                        year: non_empty(cite.cite_year),
                        rec_num: non_empty(cite.cite_recnum),
                        prefix: non_empty(cite.cite_prefix),
                        suffix: non_empty(cite.cite_suffix),
                        pages: non_empty(cite.cite_pages),
                        display_text: non_empty(cite.cite_display),
                        exclude_author: cite.exclude_author,
                        exclude_year: cite.exclude_year,
                        record: if cite.has_record {
                            Some(EndNoteRecord {
                                rec_number: non_empty(cite.rec_number),
                                ref_type_code: non_empty(cite.ref_type_num),
                                ref_type_name: non_empty(cite.ref_type_attr),
                                authors: cite.authors,
                                title: non_empty(cite.title),
                                secondary_title: non_empty(cite.secondary_title),
                                short_title: non_empty(cite.short_title),
                                full_title: non_empty(cite.full_title),
                                pages: non_empty(cite.pages),
                                volume: non_empty(cite.volume),
                                number: non_empty(cite.number),
                                year: non_empty(cite.year),
                                publisher: non_empty(cite.publisher),
                                doi: non_empty(cite.doi),
                                url: non_empty(cite.url),
                            })
                        } else {
                            None
                        },
                    });
                    cite = CiteCapture::default();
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
                    if stack.iter().any(|s| s == "author") && stack.iter().any(|s| s == "authors")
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
                    } else if stack.iter().any(|s| s == "year") && stack.iter().any(|s| s == "dates")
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
                        Some("Prefix") => cite.cite_prefix.push_str(&txt),
                        Some("Suffix") => cite.cite_suffix.push_str(&txt),
                        Some("Pages") => cite.cite_pages.push_str(&txt),
                        Some("DisplayText") => cite.cite_display.push_str(&txt),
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
                return Err(CiteError::BibParse(format!(
                    "corrupted EndNote EN.CITE XML: {err}"
                )));
            }
            _ => {}
        }
    }

    Ok(EndNoteFieldData { cites })
}

/// Converts EndNote `ADDIN EN.CITE` fields inside a single OOXML part into `{Author, Year #RecNum}`
/// plain temporary citation runs (preserving field run styling). Also removes `ADDIN EN.REFLIST` fields.
pub fn unformat_endnote_citations(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Result<(String, UnformatEndNoteReport), CiteError> {
    let (updated, report) =
        unformat_endnote_part_inner(None, doc_xml, index)?;
    Ok((updated, report))
}

/// Converts EndNote `ADDIN EN.CITE` fields across multiple OOXML parts into `{Author, Year #RecNum}`
/// temporary markers. Returns modified `(part_name, updated_xml)` pairs and a unified report.
pub fn unformat_endnote_citations_in_parts(
    parts: &[(&str, &str)],
) -> Result<(Vec<(String, String)>, UnformatEndNoteReport), CiteError> {
    let mut updated_parts = Vec::new();
    let mut total_scanned = 0usize;
    let mut total_unformatted = 0usize;
    let mut total_bib_removed = 0usize;
    let mut all_items = Vec::new();
    let mut all_warnings = Vec::new();

    for &(part_name, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        let (updated, rep) = unformat_endnote_part_inner(Some(part_name), xml, &index)?;
        total_scanned += rep.fields_scanned;
        total_unformatted += rep.fields_unformatted;
        total_bib_removed += rep.bib_fields_removed;
        all_items.extend(rep.items);
        all_warnings.extend(rep.warnings);
        if updated != xml {
            updated_parts.push((part_name.to_string(), updated));
        }
    }

    Ok((
        updated_parts,
        UnformatEndNoteReport {
            fields_scanned: total_scanned,
            fields_unformatted: total_unformatted,
            bib_fields_removed: total_bib_removed,
            items: all_items,
            warnings: all_warnings,
        },
    ))
}

fn unformat_endnote_part_inner(
    part_name: Option<&str>,
    xml: &str,
    index: &DocumentIndex,
) -> Result<(String, UnformatEndNoteReport), CiteError> {
    let mut patches = PatchSet::new();
    let mut fields_scanned = 0usize;
    let mut fields_unformatted = 0usize;
    let mut bib_fields_removed = 0usize;
    let mut items = Vec::new();
    let mut warnings = Vec::new();

    for field in &index.fields {
        match classify_instr(&field.instr_text) {
            CitationKind::EndNoteCite => {
                fields_scanned += 1;
                if !field.balanced {
                    return Err(CiteError::UnbalancedField(field.index));
                }
                match parse_endnote_en_cite_xml(&field.instr_text) {
                    Ok(parsed) => {
                        if let Some(marker) = parsed.to_temp_marker() {
                            let run_style: RunStyle =
                                extract_field_run_style(field.full_span.slice(xml));
                            let run_xml = RunBuilder::from_style(&marker, &run_style).build_xml();
                            patches.replace(field.full_span, run_xml);
                            fields_unformatted += 1;
                            items.push(UnformatEndNoteItem {
                                part: part_name.map(str::to_string),
                                field_index: field.index,
                                before: field.display_text.clone(),
                                after: marker,
                                cite_count: parsed.cites.len(),
                            });
                        } else {
                            warnings.push(format!(
                                "field #{} contained no convertible EndNote <Cite> entries",
                                field.index
                            ));
                        }
                    }
                    Err(e) => {
                        warnings.push(format!("field #{}: {e}", field.index));
                    }
                }
            }
            CitationKind::EndNoteReflist => {
                fields_scanned += 1;
                if !field.balanced {
                    return Err(CiteError::UnbalancedField(field.index));
                }
                patches.delete(field.full_span);
                bib_fields_removed += 1;
            }
            _ => {}
        }
    }

    let updated = if patches.is_empty() {
        xml.to_string()
    } else {
        patches.apply(xml)?
    };

    Ok((
        updated,
        UnformatEndNoteReport {
            fields_scanned,
            fields_unformatted,
            bib_fields_removed,
            items,
            warnings,
        },
    ))
}

fn non_empty(s: String) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn decode_basic_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub(crate) fn endnote_ref_type_to_csl(code: &str, name: &str) -> &'static str {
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

pub(crate) fn split_person_name_for_csl(name: &str) -> (String, String) {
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

pub(crate) fn extract_4digit_year(raw: &str) -> Option<String> {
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

pub(crate) fn strip_doi_prefix(raw: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::validate_citations;

    #[test]
    fn parses_endnote_en_cite_with_prefix_suffix_pages_and_unformats() {
        let field = concat!(
            "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>",
            "<w:r><w:instrText xml:space=\"preserve\"> ADDIN EN.CITE &lt;EndNote&gt;",
            "&lt;Cite&gt;&lt;Author&gt;Chemke&lt;/Author&gt;&lt;Year&gt;2020&lt;/Year&gt;&lt;RecNum&gt;41&lt;/RecNum&gt;",
            "&lt;Prefix&gt;see &lt;/Prefix&gt;&lt;Suffix&gt;, Fig. 2&lt;/Suffix&gt;&lt;Pages&gt;12-15&lt;/Pages&gt;",
            "&lt;DisplayText&gt;(see Chemke, 2020, 12-15, Fig. 2)&lt;/DisplayText&gt;",
            "&lt;record&gt;&lt;rec-number&gt;41&lt;/rec-number&gt;&lt;ref-type name=\"Journal Article\"&gt;17&lt;/ref-type&gt;",
            "&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;Chemke, Rei&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;Hadley Cell Contraction&lt;/title&gt;&lt;/titles&gt;",
            "&lt;dates&gt;&lt;year&gt;2020&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;",
            "&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;RecNum&gt;72&lt;/RecNum&gt;&lt;/Cite&gt;",
            "&lt;/EndNote&gt; </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>(see Chemke, 2020; Smith, 2023)</w:t></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
        );
        let bib_field = concat!(
            "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>",
            "<w:r><w:instrText xml:space=\"preserve\"> ADDIN EN.REFLIST </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>Chemke, R. (2020)</w:t></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Evidence </w:t></w:r>{field}</w:p><w:p>{bib_field}</w:p></w:body></w:document>"#
        );

        let idx = DocumentIndex::parse(&doc).unwrap();
        let parsed = parse_endnote_en_cite_xml(&idx.fields[0].instr_text).unwrap();
        assert_eq!(parsed.cites.len(), 2);
        assert_eq!(parsed.cites[0].rec_num.as_deref(), Some("41"));
        assert_eq!(parsed.cites[0].prefix.as_deref(), Some("see"));
        assert_eq!(parsed.cites[0].suffix.as_deref(), Some(", Fig. 2"));
        assert_eq!(parsed.cites[0].pages.as_deref(), Some("12-15"));
        assert_eq!(
            parsed.to_temp_marker().as_deref(),
            Some("{see\\Chemke, 2020 #41@12-15, Fig. 2; Smith, 2023 #72}")
        );

        let (unformatted, rep) = unformat_endnote_citations(&doc, &idx).unwrap();
        assert_eq!(rep.fields_scanned, 2);
        assert_eq!(rep.fields_unformatted, 1);
        assert_eq!(rep.bib_fields_removed, 1);
        assert!(!unformatted.contains("ADDIN EN.CITE"));
        assert!(!unformatted.contains("ADDIN EN.REFLIST"));
        assert!(unformatted.contains("{see\\Chemke, 2020 #41@12-15, Fig. 2; Smith, 2023 #72}"));

        let idx2 = DocumentIndex::parse(&unformatted).unwrap();
        assert!(validate_citations(&unformatted, &idx2).is_ok());
    }
}
