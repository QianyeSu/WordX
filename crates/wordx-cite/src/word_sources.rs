use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::CiteError;
use crate::backend::BibEntry;
use crate::endnote::{extract_4digit_year, strip_doi_prefix};

/// A single bibliographic source parsed from Word built-in OOXML `customXml` (`b:Sources`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WordSourceEntry {
    pub tag: String,
    pub source_type: String,
    pub title: String,
    pub year: String,
    /// `(Last, First)` pairs from `<b:NameList><b:Person>` under `<b:Author>`.
    pub authors: Vec<(String, String)>,
    pub corporate_authors: Vec<String>,
    #[serde(default)]
    pub editors: Vec<(String, String)>,
    #[serde(default)]
    pub corporate_editors: Vec<String>,
    #[serde(default)]
    pub translators: Vec<(String, String)>,
    #[serde(default)]
    pub corporate_translators: Vec<String>,
    pub journal: Option<String>,
    pub book_title: Option<String>,
    pub volume: Option<String>,
    pub issue: Option<String>,
    pub pages: Option<String>,
    pub publisher: Option<String>,
    pub doi: Option<String>,
    pub url: Option<String>,
}

fn build_csl_role_list(
    persons: &[(String, String)],
    corporates: &[String],
    first_fallback: &mut String,
) -> Vec<Value> {
    let mut out = Vec::new();
    for (last, first) in persons {
        let fam = last.trim();
        let giv = first.trim();
        if first_fallback.is_empty() && !fam.is_empty() {
            *first_fallback = fam.to_string();
        }
        if giv.is_empty() {
            if !fam.is_empty() {
                out.push(json!({ "literal": fam }));
            }
        } else {
            out.push(json!({ "family": fam, "given": giv }));
        }
    }
    for corp in corporates {
        let t = corp.trim();
        if t.is_empty() {
            continue;
        }
        if first_fallback.is_empty() {
            *first_fallback = t.to_string();
        }
        out.push(json!({ "literal": t }));
    }
    out
}

impl WordSourceEntry {
    /// Converts this Word `b:Source` into a normalized [`BibEntry`] keyed by `<b:Tag>`.
    pub fn to_bib_entry(&self) -> BibEntry {
        let mut first_author = String::new();
        let csl_authors =
            build_csl_role_list(&self.authors, &self.corporate_authors, &mut first_author);
        let mut first_editor = String::new();
        let csl_editors =
            build_csl_role_list(&self.editors, &self.corporate_editors, &mut first_editor);
        let mut first_translator = String::new();
        let csl_translators = build_csl_role_list(
            &self.translators,
            &self.corporate_translators,
            &mut first_translator,
        );
        if first_author.is_empty() {
            first_author = if !first_editor.is_empty() {
                first_editor
            } else {
                "Unknown".to_string()
            };
        }

        let year = extract_4digit_year(&self.year).unwrap_or_else(|| self.year.trim().to_string());
        let key = if self.tag.trim().is_empty() {
            let alpha: String = first_author
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            format!("{}{}", if alpha.is_empty() { "Ref" } else { &alpha }, year)
        } else {
            self.tag.trim().to_string()
        };
        let uri = format!("urn:wordx:wordsources:{key}");

        let mut csl = Map::new();
        csl.insert("id".to_string(), json!(uri));
        csl.insert("citation-key".to_string(), json!(key));
        csl.insert(
            "type".to_string(),
            json!(word_source_type_to_csl(&self.source_type)),
        );
        if !self.title.trim().is_empty() {
            csl.insert("title".to_string(), json!(self.title.trim()));
        }
        if let Some(ref c) = self.journal.as_ref().or(self.book_title.as_ref()) {
            let t = c.trim();
            if !t.is_empty() {
                csl.insert("container-title".to_string(), json!(t));
            }
        }
        if let Some(ref v) = self.volume {
            let t = v.trim();
            if !t.is_empty() {
                csl.insert("volume".to_string(), json!(t));
            }
        }
        if let Some(ref i) = self.issue {
            let t = i.trim();
            if !t.is_empty() {
                csl.insert("issue".to_string(), json!(t));
            }
        }
        if let Some(ref p) = self.pages {
            let t = p.trim();
            if !t.is_empty() {
                csl.insert("page".to_string(), json!(t));
            }
        }
        if let Some(ref p) = self.publisher {
            let t = p.trim();
            if !t.is_empty() {
                csl.insert("publisher".to_string(), json!(t));
            }
        }
        if let Some(ref d) = self.doi {
            let clean = strip_doi_prefix(d);
            if !clean.is_empty() {
                csl.insert("DOI".to_string(), json!(clean));
            }
        }
        if let Some(ref u) = self.url {
            let t = u.trim();
            if !t.is_empty() {
                csl.insert("URL".to_string(), json!(t));
            }
        }
        if !csl_authors.is_empty() {
            csl.insert("author".to_string(), Value::Array(csl_authors));
        }
        if !csl_editors.is_empty() {
            csl.insert("editor".to_string(), Value::Array(csl_editors));
        }
        if !csl_translators.is_empty() {
            csl.insert("translator".to_string(), Value::Array(csl_translators));
        }
        if let Ok(yn) = year.parse::<i64>() {
            csl.insert("issued".to_string(), json!({ "date-parts": [[yn]] }));
        }

        BibEntry {
            key,
            uri,
            title: self.title.trim().to_string(),
            first_author,
            year,
            csl_json: Value::Object(csl),
        }
    }
}

fn word_source_type_to_csl(ty: &str) -> &'static str {
    match ty.trim() {
        "JournalArticle" | "ArticleInAPeriodical" => "article-journal",
        "Book" => "book",
        "BookSection" => "chapter",
        "ConferenceProceedings" => "paper-conference",
        "Report" => "report",
        "InternetSite" | "DocumentFromInternetSite" | "ElectronicSource" => "webpage",
        _ => "article-journal",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContributorRole {
    Author,
    Editor,
    Translator,
    Other,
}

fn current_contributor_role(stack: &[String]) -> ContributorRole {
    for tag in stack.iter().rev() {
        match tag.as_str() {
            "Editor" => return ContributorRole::Editor,
            "Translator" => return ContributorRole::Translator,
            "BookAuthor" | "Compiler" | "Director" | "Performer" | "ProducerName" | "Writer"
            | "Counsel" | "Interviewee" | "Interviewer" | "Inventor" | "Artist" | "Composer"
            | "Conductor" => return ContributorRole::Other,
            "Author" => return ContributorRole::Author,
            "Source" => break,
            _ => {}
        }
    }
    ContributorRole::Author
}

#[derive(Default)]
struct SourceTextBuffers {
    person_last: String,
    person_first: String,
    person_middle: String,
    corporate: String,
    in_person: bool,
    in_corporate: bool,
}

/// Parses Word built-in bibliography `customXml/item*.xml` (`b:Sources`).
/// Non-bibliography `customXml` payloads cleanly return an empty `Vec`.
pub fn parse_word_sources_xml(xml: &str) -> Result<Vec<WordSourceEntry>, CiteError> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<String> = Vec::new();
    let mut is_sources_doc = false;
    let mut cur_source: Option<WordSourceEntry> = None;
    let mut bufs = SourceTextBuffers::default();
    let mut out = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let local = e.local_name().as_ref().to_string();
                if stack.is_empty() && local == "Sources" {
                    is_sources_doc = true;
                } else if is_sources_doc {
                    if local == "Source" {
                        cur_source = Some(WordSourceEntry::default());
                    } else if local == "Person" && stack.iter().any(|s| s == "NameList") {
                        bufs.in_person = true;
                        bufs.person_last.clear();
                        bufs.person_first.clear();
                        bufs.person_middle.clear();
                    } else if local == "Corporate" && cur_source.is_some() {
                        bufs.in_corporate = true;
                        bufs.corporate.clear();
                    }
                }
                stack.push(local);
            }
            Ok(Event::End(ref e)) => {
                let local = e.local_name().as_ref().to_string();
                if is_sources_doc {
                    if local == "Person" && bufs.in_person {
                        bufs.in_person = false;
                        if let Some(ref mut src) = cur_source {
                            let given = if bufs.person_middle.trim().is_empty() {
                                bufs.person_first.trim().to_string()
                            } else {
                                format!(
                                    "{} {}",
                                    bufs.person_first.trim(),
                                    bufs.person_middle.trim()
                                )
                                .trim()
                                .to_string()
                            };
                            let fam = bufs.person_last.trim().to_string();
                            if !fam.is_empty() || !given.is_empty() {
                                match current_contributor_role(&stack) {
                                    ContributorRole::Author => src.authors.push((fam, given)),
                                    ContributorRole::Editor => src.editors.push((fam, given)),
                                    ContributorRole::Translator => {
                                        src.translators.push((fam, given));
                                    }
                                    ContributorRole::Other => {}
                                }
                            }
                        }
                    } else if local == "Corporate" && bufs.in_corporate {
                        bufs.in_corporate = false;
                        if let Some(ref mut src) = cur_source {
                            let t = bufs.corporate.trim();
                            if !t.is_empty() {
                                match current_contributor_role(&stack) {
                                    ContributorRole::Author => {
                                        src.corporate_authors.push(t.to_string());
                                    }
                                    ContributorRole::Editor => {
                                        src.corporate_editors.push(t.to_string());
                                    }
                                    ContributorRole::Translator => {
                                        src.corporate_translators.push(t.to_string());
                                    }
                                    ContributorRole::Other => {}
                                }
                            }
                        }
                    } else if local == "Source" {
                        if let Some(src) = cur_source.take() {
                            out.push(src);
                        }
                    }
                }
                if stack.last().is_some_and(|top| top == &local) {
                    stack.pop();
                }
            }
            Ok(Event::Text(ref e)) if is_sources_doc => {
                let txt = e.xml10_content();
                push_source_text(cur_source.as_mut(), &stack, &mut bufs, &txt);
            }
            Ok(Event::CData(ref e)) if is_sources_doc => {
                let txt = e.as_ref();
                push_source_text(cur_source.as_mut(), &stack, &mut bufs, txt);
            }
            Ok(Event::GeneralRef(ref e)) if is_sources_doc => {
                if let Ok(txt) = wordx_span::decode_general_ref(e) {
                    push_source_text(cur_source.as_mut(), &stack, &mut bufs, &txt);
                }
            }
            Err(err) => {
                return Err(CiteError::BibParse(format!(
                    "invalid Word b:Sources XML: {err}"
                )));
            }
            _ => {}
        }
    }
    Ok(out)
}

fn push_source_text(
    cur_source: Option<&mut WordSourceEntry>,
    stack: &[String],
    bufs: &mut SourceTextBuffers,
    txt: &str,
) {
    if txt.is_empty() {
        return;
    }
    let Some(src) = cur_source else {
        return;
    };
    let leaf = stack.last().map(String::as_str).unwrap_or("");
    if bufs.in_person {
        match leaf {
            "Last" => bufs.person_last.push_str(txt),
            "First" => bufs.person_first.push_str(txt),
            "Middle" => bufs.person_middle.push_str(txt),
            _ => {}
        }
    } else if bufs.in_corporate && leaf == "Corporate" {
        bufs.corporate.push_str(txt);
    } else {
        match leaf {
            "Tag" => src.tag.push_str(txt),
            "SourceType" => src.source_type.push_str(txt),
            "Title" => src.title.push_str(txt),
            "Year" => src.year.push_str(txt),
            "JournalName" => append_opt(&mut src.journal, txt),
            "BookTitle" | "ConferenceName" => append_opt(&mut src.book_title, txt),
            "Volume" => append_opt(&mut src.volume, txt),
            "Issue" => append_opt(&mut src.issue, txt),
            "Pages" => append_opt(&mut src.pages, txt),
            "Publisher" => append_opt(&mut src.publisher, txt),
            "DOI" => append_opt(&mut src.doi, txt),
            "URL" => append_opt(&mut src.url, txt),
            _ => {}
        }
    }
}

/// Scans `customXml/item*.xml` parts and extracts all Word `b:Sources` entries.
pub fn scan_word_sources_in_parts(
    parts: &[(&str, &str)],
) -> Result<Vec<WordSourceEntry>, CiteError> {
    let mut all = Vec::new();
    for &(name, xml) in parts {
        if !name.starts_with("customXml/") || !name.ends_with(".xml") {
            continue;
        }
        all.extend(parse_word_sources_xml(xml)?);
    }
    Ok(all)
}

fn append_opt(slot: &mut Option<String>, txt: &str) {
    match slot {
        Some(existing) => existing.push_str(txt),
        None => *slot = Some(txt.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_word_builtin_b_sources_xml_into_bib_entries() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<b:Sources xmlns:b="http://schemas.openxmlformats.org/officeDocument/2006/bibliography">
  <b:Source>
    <b:Tag>Smith2020</b:Tag>
    <b:SourceType>JournalArticle</b:SourceType>
    <b:Author><b:Author><b:NameList>
      <b:Person><b:Last>Smith</b:Last><b:First>Alice</b:First></b:Person>
      <b:Person><b:Last>Polvani</b:Last><b:First>Lorenzo</b:First><b:Middle>M.</b:Middle></b:Person>
    </b:NameList></b:Author></b:Author>
    <b:Title>Adaptive mesh contraction</b:Title>
    <b:JournalName>Nature Climate Change</b:JournalName>
    <b:Year>2020</b:Year>
    <b:Volume>10</b:Volume>
    <b:Issue>4</b:Issue>
    <b:Pages>300-308</b:Pages>
    <b:DOI>10.1038/s41558-020-0001</b:DOI>
  </b:Source>
  <b:Source>
    <b:Tag>WMO2024</b:Tag>
    <b:SourceType>Report</b:SourceType>
    <b:Author><b:Author><b:Corporate>World Meteorological Organization</b:Corporate></b:Author></b:Author>
    <b:Title>State of the Global Climate</b:Title>
    <b:Year>2024</b:Year>
  </b:Source>
</b:Sources>"#;

        let sources = scan_word_sources_in_parts(&[("customXml/item1.xml", xml)]).unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].tag, "Smith2020");
        assert_eq!(sources[0].authors.len(), 2);
        let bib0 = sources[0].to_bib_entry();
        assert_eq!(bib0.key, "Smith2020");
        assert_eq!(bib0.first_author, "Smith");
        assert_eq!(bib0.year, "2020");
        assert_eq!(bib0.csl_json["type"], "article-journal");
        assert_eq!(bib0.csl_json["DOI"], "10.1038/s41558-020-0001");

        let bib1 = sources[1].to_bib_entry();
        assert_eq!(bib1.key, "WMO2024");
        assert_eq!(bib1.first_author, "World Meteorological Organization");
        assert_eq!(bib1.csl_json["type"], "report");
    }
}
