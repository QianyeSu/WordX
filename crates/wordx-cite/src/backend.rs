use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{RunBuilder, RunStyle, escape_xml_text};

use crate::CiteError;

static CITATION_SEQ: AtomicU64 = AtomicU64::new(1);

/// Generates a unique 8-character alphanumeric Zotero `citationID`.
pub fn generate_citation_id() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let seq = CITATION_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let mut seed = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let idx = ((seed >> 32) as usize) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Mode used when inserting new citations into a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationInsertMode {
    Live,
    Placeholder,
    EndnoteTemp,
}

/// Per-item CSL citation attributes (`locator`, `label`, `prefix`, `suffix`, `suppress-author`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationItemSpec {
    pub key: String,
    #[serde(default)]
    pub locator: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub suffix: Option<String>,
    #[serde(default, rename = "suppress-author", alias = "suppress_author")]
    pub suppress_author: bool,
}

/// A resolved bibliographic entry paired with optional per-item CSL citation attributes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedCitationItem {
    pub entry: BibEntry,
    #[serde(default)]
    pub spec: CitationItemSpec,
}

/// Converts a `ResolvedCitationItem` into a CSL `citationItems[]` JSON object,
/// omitting unset optional attributes (`locator`, `label`, `prefix`, `suffix`, `suppress-author`).
pub fn resolved_item_to_citation_item(item: &ResolvedCitationItem, fallback_id: usize) -> Value {
    let e = &item.entry;
    let item_id = e
        .csl_json
        .get("id")
        .cloned()
        .unwrap_or_else(|| json!(fallback_id));
    let mut item_data = e.csl_json.clone();
    if let Some(obj) = item_data.as_object_mut() {
        obj.entry("id".to_string()).or_insert_with(|| item_id.clone());
    }

    let mut map = serde_json::Map::new();
    map.insert("id".to_string(), item_id);
    map.insert("uris".to_string(), json!([e.uri]));
    map.insert("itemData".to_string(), item_data);

    if let Some(loc) = item
        .spec
        .locator
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("locator".to_string(), json!(loc));
        let lbl = item
            .spec
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("page");
        map.insert("label".to_string(), json!(lbl));
    } else if let Some(lbl) = item
        .spec
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("label".to_string(), json!(lbl));
    }

    if let Some(pfx) = item
        .spec
        .prefix
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        map.insert("prefix".to_string(), json!(pfx));
    }
    if let Some(sfx) = item
        .spec
        .suffix
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        map.insert("suffix".to_string(), json!(sfx));
    }
    if item.spec.suppress_author {
        map.insert("suppress-author".to_string(), json!(true));
    }

    Value::Object(map)
}

/// Normalized bibliographic entry returned by any citation backend (Zotero SQLite,
/// Zotero Local API, EndNote library, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BibEntry {
    pub key: String,
    pub uri: String,
    pub title: String,
    pub first_author: String,
    pub year: String,
    pub csl_json: Value,
}

/// Pluggable trait implemented by citation backends (Zotero, future EndNote, etc.).
pub trait CitationBackend {
    fn name(&self) -> &'static str;
    fn search(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError>;
    fn render_citation_xml(
        &self,
        entries: &[BibEntry],
        display_label: &str,
        mode: CitationInsertMode,
    ) -> Result<String, CiteError>;
}

/// Conservative human-in-the-loop placeholder builder (yellow highlight `[Ref: ...]`).
pub struct ZoteroPlaceholderBackend;

impl CitationBackend for ZoteroPlaceholderBackend {
    fn name(&self) -> &'static str {
        "zotero-placeholder"
    }

    fn search(&self, _query: &str, _limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        Ok(Vec::new())
    }

    fn render_citation_xml(
        &self,
        entries: &[BibEntry],
        display_label: &str,
        _mode: CitationInsertMode,
    ) -> Result<String, CiteError> {
        let label = if !display_label.trim().is_empty() {
            display_label.to_string()
        } else if entries.is_empty() {
            "[Ref: citation]".to_string()
        } else {
            let joined: Vec<String> = entries
                .iter()
                .map(|e| format!("{} {}", e.first_author, e.year))
                .collect();
            format!("[Ref: {}]", joined.join("; "))
        };
        Ok(RunBuilder::new(label).highlight("yellow").build_xml())
    }
}

/// Builds a valid, properly double-escaped Word `ADDIN ZOTERO_ITEM CSL_CITATION`
/// dynamic field using `serde_json` so backslash escapes (`\\super`) never degrade.
pub struct ZoteroLiveBuilder;

impl ZoteroLiveBuilder {
    pub fn build_field_xml(
        citation_id: &str,
        entries: &[BibEntry],
        display_text: &str,
        superscript: bool,
    ) -> Result<String, CiteError> {
        Self::build_field_xml_styled(
            citation_id,
            entries,
            display_text,
            superscript,
            &RunStyle::default(),
        )
    }

    pub fn build_field_xml_styled(
        citation_id: &str,
        entries: &[BibEntry],
        display_text: &str,
        superscript: bool,
        style: &RunStyle,
    ) -> Result<String, CiteError> {
        let resolved: Vec<ResolvedCitationItem> = entries
            .iter()
            .map(|e| ResolvedCitationItem {
                entry: e.clone(),
                spec: CitationItemSpec {
                    key: e.key.clone(),
                    ..Default::default()
                },
            })
            .collect();
        Self::build_field_xml_with_specs(
            citation_id,
            &resolved,
            display_text,
            superscript,
            style,
        )
    }

    pub fn build_field_xml_with_specs(
        citation_id: &str,
        items_with_specs: &[ResolvedCitationItem],
        display_text: &str,
        superscript: bool,
        style: &RunStyle,
    ) -> Result<String, CiteError> {
        Self::build_field_xml_with_specs_and_note_index(
            citation_id,
            items_with_specs,
            display_text,
            superscript,
            style,
            0,
        )
    }

    pub fn build_field_xml_with_specs_and_note_index(
        citation_id: &str,
        items_with_specs: &[ResolvedCitationItem],
        display_text: &str,
        superscript: bool,
        style: &RunStyle,
        note_index: u64,
    ) -> Result<String, CiteError> {
        if items_with_specs.is_empty() {
            return Err(CiteError::EmptyEntries);
        }

        let formatted_citation = if superscript {
            format!(r"\super {display_text}\nosupersub{{}}")
        } else {
            display_text.to_string()
        };

        let items: Vec<Value> = items_with_specs
            .iter()
            .enumerate()
            .map(|(i, item)| resolved_item_to_citation_item(item, i + 1))
            .collect();

        let payload = json!({
            "citationID": citation_id,
            "properties": {
                "unsorted": false,
                "formattedCitation": formatted_citation,
                "plainCitation": display_text,
                "noteIndex": note_index
            },
            "citationItems": items,
            "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json"
        });

        let json_str = serde_json::to_string(&payload)?;
        let full_instr = format!(" ADDIN ZOTERO_ITEM CSL_CITATION {json_str} ");
        let field_rpr = RunBuilder::from_style("", style).build_rpr_xml();
        let display_run = RunBuilder::from_style(display_text, style)
            .superscript(superscript)
            .build_xml();

        // Chunk instruction text at <= 512 chars per <w:instrText> run, matching native Word behavior.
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
}

/// Builds a valid Word `ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY`
/// bibliography field inheriting `style`.
pub fn build_zotero_bib_field_xml(style: &RunStyle) -> String {
    let field_rpr = RunBuilder::from_style("", style).build_rpr_xml();
    let instr = r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#;
    let display_run = RunBuilder::from_style(" ", style).build_xml();
    format!(
        "<w:r>{field_rpr}<w:fldChar w:fldCharType=\"begin\"/></w:r>\
         <w:r>{field_rpr}<w:instrText xml:space=\"preserve\">{}</w:instrText></w:r>\
         <w:r>{field_rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>\
         {display_run}\
         <w:r>{field_rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>",
        escape_xml_text(instr)
    )
}

impl ZoteroPlaceholderBackend {
    pub fn build_placeholder_xml_styled(
        entries: &[BibEntry],
        display_label: &str,
        style: &RunStyle,
    ) -> String {
        let label = if !display_label.trim().is_empty() {
            display_label.to_string()
        } else if entries.is_empty() {
            "[Ref: citation]".to_string()
        } else {
            let joined: Vec<String> = entries
                .iter()
                .map(|e| format!("{} {}", e.first_author, e.year))
                .collect();
            format!("[Ref: {}]", joined.join("; "))
        };
        RunBuilder::from_style(label, style)
            .highlight("yellow")
            .build_xml()
    }
}

/// Builds Clarivate EndNote CWYW temporary citations (`{Author, Year #RecNum}`).
pub struct EndnoteTempBuilder;

impl EndnoteTempBuilder {
    /// Formats one or more entries into EndNote CWYW temporary syntax `{FirstAuthor, Year #Rec}`.
    pub fn format_label(entries: &[BibEntry]) -> Result<String, CiteError> {
        if entries.is_empty() {
            return Err(CiteError::EmptyEntries);
        }
        let mut parts = Vec::with_capacity(entries.len());
        for entry in entries {
            let rec_num = entry.csl_json.get("_record_number").and_then(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
            let author = if entry.first_author.trim().is_empty() {
                "Unknown"
            } else {
                entry.first_author.trim()
            };
            let year = entry.year.trim();
            let item = match (year.is_empty(), rec_num) {
                (false, Some(rec)) => format!("{author}, {year} #{rec}"),
                (false, None) => format!("{author}, {year}"),
                (true, Some(rec)) => format!("{author} #{rec}"),
                (true, None) => author.to_string(),
            };
            parts.push(item);
        }
        Ok(format!("{{{}}}", parts.join("; ")))
    }

    /// Renders EndNote temporary citation XML inheriting `style`.
    pub fn build_temp_xml_styled(entries: &[BibEntry], style: &RunStyle) -> Result<String, CiteError> {
        let label = Self::format_label(entries)?;
        Ok(RunBuilder::from_style(label, style).build_xml())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_zotero_instr_text_at_512_chars_and_matches_item_ids() {
        let long_title = "Ocean Circulation ".repeat(40);
        let entry = BibEntry {
            key: "ABCD1234".to_string(),
            uri: "http://zotero.org/users/12345678/items/ABCD1234".to_string(),
            title: long_title.clone(),
            first_author: "Frierson".to_string(),
            year: "2013".to_string(),
            csl_json: json!({ "id": 777, "type": "article-journal", "title": long_title }),
        };
        let xml = ZoteroLiveBuilder::build_field_xml("cidTest1", &[entry], "1", true).unwrap();

        let mut chunks = Vec::new();
        let mut rest = xml.as_str();
        while let Some(pos) = rest.find("<w:instrText") {
            let gt = rest[pos..].find('>').unwrap() + pos + 1;
            let end = rest[gt..].find("</w:instrText>").unwrap() + gt;
            let text = &rest[gt..end];
            assert!(text.chars().count() <= 512 || text.contains("&quot;"));
            chunks.push(text.to_string());
            rest = &rest[end + 14..];
        }
        assert!(chunks.len() >= 2);
        let joined = chunks.concat().replace("&quot;", "\"");
        let json_part = joined.split("CSL_CITATION ").nth(1).unwrap().trim();
        let parsed: Value = serde_json::from_str(json_part).unwrap();
        assert_eq!(parsed["citationItems"][0]["id"], 777);
        assert_eq!(parsed["citationItems"][0]["itemData"]["id"], 777);
        assert!(parsed["citationItems"][0].get("locator").is_none());
        assert!(parsed["citationItems"][0].get("suppress-author").is_none());
    }

    #[test]
    fn serializes_rich_csl_item_specs_only_when_set() {
        let entry1 = BibEntry {
            key: "K1".to_string(),
            uri: "http://zotero.org/users/99/items/K1".to_string(),
            title: "Paper One".to_string(),
            first_author: "Chemke".to_string(),
            year: "2024".to_string(),
            csl_json: json!({ "id": 10, "type": "article-journal", "title": "Paper One" }),
        };
        let entry2 = BibEntry {
            key: "K2".to_string(),
            uri: "http://zotero.org/users/99/items/K2".to_string(),
            title: "Paper Two".to_string(),
            first_author: "Hu".to_string(),
            year: "2018".to_string(),
            csl_json: json!({ "id": 20, "type": "article-journal", "title": "Paper Two" }),
        };
        let items = vec![
            ResolvedCitationItem {
                entry: entry1,
                spec: CitationItemSpec {
                    key: "K1".to_string(),
                    locator: Some("12".to_string()),
                    label: None, // defaults to "page"
                    prefix: Some("see ".to_string()),
                    suffix: Some("; cf. Fig. 2".to_string()),
                    suppress_author: true,
                },
            },
            ResolvedCitationItem {
                entry: entry2,
                spec: CitationItemSpec::default(),
            },
        ];

        let xml = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cidRich1",
            &items,
            "(see 2024, p. 12; cf. Fig. 2; Hu, 2018)",
            false,
            &RunStyle::default(),
        )
        .unwrap();
        let mut chunks = Vec::new();
        let mut rest = xml.as_str();
        while let Some(pos) = rest.find("<w:instrText") {
            let gt = rest[pos..].find('>').unwrap() + pos + 1;
            let end = rest[gt..].find("</w:instrText>").unwrap() + gt;
            chunks.push(&rest[gt..end]);
            rest = &rest[end + 14..];
        }
        let joined = chunks.concat().replace("&quot;", "\"");
        let json_part = joined.split("CSL_CITATION ").nth(1).unwrap().trim();
        let parsed: Value = serde_json::from_str(json_part).unwrap();
        let c0 = &parsed["citationItems"][0];
        assert_eq!(c0["locator"], "12");
        assert_eq!(c0["label"], "page");
        assert_eq!(c0["prefix"], "see ");
        assert_eq!(c0["suffix"], "; cf. Fig. 2");
        assert_eq!(c0["suppress-author"], true);

        let c1 = &parsed["citationItems"][1];
        assert!(c1.get("locator").is_none());
        assert!(c1.get("label").is_none());
        assert!(c1.get("prefix").is_none());
        assert!(c1.get("suffix").is_none());
        assert!(c1.get("suppress-author").is_none());
    }
}
