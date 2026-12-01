use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::{ByteSpan, DocumentIndex};

/// Supported citation manager field / control types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationKind {
    ZoteroItem,
    ZoteroBibl,
    EndNoteCite,
    EndNoteReflist,
    MendeleyLegacy,
    MendeleySdt,
    NoteExpressRef,
    NoteExpressBib,
    WordBuiltIn,
    OtherField,
}

impl CitationKind {
    pub fn manager_name(self) -> &'static str {
        match self {
            Self::ZoteroItem | Self::ZoteroBibl => "zotero",
            Self::EndNoteCite | Self::EndNoteReflist => "endnote",
            Self::MendeleyLegacy | Self::MendeleySdt => "mendeley",
            Self::NoteExpressRef | Self::NoteExpressBib => "noteexpress",
            Self::WordBuiltIn => "word",
            Self::OtherField => "other",
        }
    }

    pub fn is_citation_or_bib(self) -> bool {
        !matches!(self, Self::OtherField)
    }
}

/// A detected citation or bibliography field in `word/document.xml` (or footnotes/endnotes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedCitation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub field_index: Option<usize>,
    pub kind: CitationKind,
    pub span: ByteSpan,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub item_keys: Vec<String>,
    pub display_text: String,
    pub balanced: bool,
}

impl DetectedCitation {
    /// Compact token-efficient marker for `wordx read` Markdown output.
    pub fn compact_marker(&self) -> String {
        let disp = self.display_text.trim();
        match self.kind {
            CitationKind::ZoteroItem => {
                if !self.item_keys.is_empty() {
                    format!("[@zot:{}|{}]", self.item_keys.join(","), disp)
                } else {
                    format!("[@zot|{}]", disp)
                }
            }
            CitationKind::ZoteroBibl => "[@zot:BIBLIOGRAPHY]".to_string(),
            CitationKind::EndNoteCite => format!("[@en|{}]", disp),
            CitationKind::EndNoteReflist => "[@en:BIBLIOGRAPHY]".to_string(),
            CitationKind::MendeleyLegacy | CitationKind::MendeleySdt => {
                format!("[@mendeley|{}]", disp)
            }
            CitationKind::NoteExpressRef => format!("[@ne|{}]", disp),
            CitationKind::NoteExpressBib => "[@ne:BIBLIOGRAPHY]".to_string(),
            CitationKind::WordBuiltIn => format!("[@cite|{}]", disp),
            CitationKind::OtherField => disp.to_string(),
        }
    }
}

pub fn classify_instr(instr: &str) -> CitationKind {
    let trimmed = instr.trim();
    if trimmed.starts_with("ADDIN ZOTERO_ITEM") {
        CitationKind::ZoteroItem
    } else if trimmed.starts_with("ADDIN ZOTERO_BIBL") {
        CitationKind::ZoteroBibl
    } else if trimmed.starts_with("ADDIN EN.CITE") {
        CitationKind::EndNoteCite
    } else if trimmed.starts_with("ADDIN EN.REFLIST") {
        CitationKind::EndNoteReflist
    } else if trimmed.starts_with("ADDIN CSL_CITATION") {
        CitationKind::MendeleyLegacy
    } else if trimmed.starts_with("ADDIN NE.Ref") {
        CitationKind::NoteExpressRef
    } else if trimmed.starts_with("ADDIN NE.Bib") {
        CitationKind::NoteExpressBib
    } else if trimmed.starts_with("CITATION ")
        || trimmed == "CITATION"
        || trimmed.starts_with("BIBLIOGRAPHY ")
        || trimmed == "BIBLIOGRAPHY"
    {
        CitationKind::WordBuiltIn
    } else {
        CitationKind::OtherField
    }
}

/// Extracts Zotero `citationID` and `itemKey` list from `ADDIN ZOTERO_ITEM CSL_CITATION {...}`.
pub fn extract_zotero_metadata(instr: &str) -> (Option<String>, Vec<String>) {
    let Some(json_str) = extract_zotero_json_slice(instr) else {
        return (None, Vec::new());
    };
    let Ok(val) = serde_json::from_str::<Value>(json_str) else {
        return (None, Vec::new());
    };
    let citation_id = val
        .get("citationID")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut keys = Vec::new();
    if let Some(items) = val.get("citationItems").and_then(|v| v.as_array()) {
        for item in items {
            if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
                for uri in uris {
                    if let Some(u) = uri.as_str() {
                        if let Some(key) = u.rsplit('/').next() {
                            if !key.is_empty() && !keys.iter().any(|k| k == key) {
                                keys.push(key.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    (citation_id, keys)
}

pub fn extract_zotero_json_slice(instr: &str) -> Option<&str> {
    let trimmed = instr.trim();
    if let Some(rest) = trimmed.strip_prefix("ADDIN ZOTERO_ITEM CSL_CITATION") {
        Some(rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("ADDIN ZOTERO_ITEM") {
        Some(rest.trim())
    } else {
        None
    }
}

/// Detects all citation/bibliography fields and Mendeley SDT blocks in a single XML part.
pub fn detect_citations(xml: &str, index: &DocumentIndex) -> Vec<DetectedCitation> {
    detect_citations_inner(None, xml, index)
}

/// Detects all citation/bibliography fields and Mendeley SDT blocks in a named OOXML part.
pub fn detect_citations_in_part(
    part_name: &str,
    xml: &str,
    index: &DocumentIndex,
) -> Vec<DetectedCitation> {
    detect_citations_inner(Some(part_name), xml, index)
}

fn detect_citations_inner(
    part_name: Option<&str>,
    xml: &str,
    index: &DocumentIndex,
) -> Vec<DetectedCitation> {
    let mut out = Vec::new();
    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !kind.is_citation_or_bib() {
            continue;
        }
        let (citation_id, item_keys) = match kind {
            CitationKind::ZoteroItem => extract_zotero_metadata(&field.instr_text),
            CitationKind::WordBuiltIn => {
                let mut keys = Vec::new();
                let mut tokens = field.instr_text.split_whitespace();
                if tokens.next().is_some_and(|kw| kw == "CITATION") {
                    if let Some(tag) = tokens.next().filter(|t| !t.starts_with('\\')) {
                        keys.push(tag.to_string());
                    }
                }
                (None, keys)
            }
            _ => (None, Vec::new()),
        };
        out.push(DetectedCitation {
            part: part_name.map(str::to_string),
            field_index: Some(field.index),
            kind,
            span: field.full_span,
            para_idx: field.para_idx,
            citation_id,
            item_keys,
            display_text: field.display_text.clone(),
            balanced: field.balanced,
        });
    }

    for sdt_span in &index.sdt_citation_spans {
        let slice = sdt_span.slice(xml);
        let para_idx = index
            .paragraphs
            .iter()
            .position(|p| p.span.start <= sdt_span.start && sdt_span.end <= p.span.end);
        out.push(DetectedCitation {
            part: part_name.map(str::to_string),
            field_index: None,
            kind: CitationKind::MendeleySdt,
            span: *sdt_span,
            para_idx,
            citation_id: None,
            item_keys: Vec::new(),
            display_text: extract_plain_w_t(slice),
            balanced: true,
        });
    }

    out
}

fn extract_plain_w_t(fragment: &str) -> String {
    let mut out = String::new();
    let mut reader = quick_xml::Reader::from_str(fragment);
    let mut in_t = false;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            Ok(quick_xml::events::Event::Start(ref e)) if e.name().as_ref() == "w:t" => {
                in_t = true;
            }
            Ok(quick_xml::events::Event::End(ref e)) if e.name().as_ref() == "w:t" => {
                in_t = false;
            }
            Ok(quick_xml::events::Event::Text(ref e)) if in_t => {
                out.push_str(&e.xml10_content());
            }
            Ok(quick_xml::events::Event::GeneralRef(ref e)) if in_t => {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    out.push_str(&t);
                }
            }
            _ => {}
        }
    }
    out
}
