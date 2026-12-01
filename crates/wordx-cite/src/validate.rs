use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::DocumentIndex;

use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};

/// Single citation validation failure caught before writing to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitationErrorItem {
    pub field_index: usize,
    pub kind: CitationKind,
    pub para_idx: Option<usize>,
    pub message: String,
    pub snippet: String,
}

/// Pre-write citation integrity summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitationValidationReport {
    pub total_fields: usize,
    pub zotero_items: usize,
    pub zotero_bibs: usize,
    pub endnote_cites: usize,
    pub mendeley_cites: usize,
    pub noteexpress_cites: usize,
    pub errors: Vec<CitationErrorItem>,
}

impl CitationValidationReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

fn snippet(s: &str) -> String {
    s.chars().take(120).collect()
}

/// Validates every citation field across `word/document.xml` (JSON escapes for
/// Zotero/Mendeley, XML well-formedness for EndNote, and `begin`/`end` balance).
pub fn validate_citations(_xml: &str, index: &DocumentIndex) -> CitationValidationReport {
    let mut report = CitationValidationReport {
        total_fields: 0,
        zotero_items: 0,
        zotero_bibs: 0,
        endnote_cites: 0,
        mendeley_cites: index.sdt_citation_spans.len(),
        noteexpress_cites: 0,
        errors: Vec::new(),
    };

    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !kind.is_citation_or_bib() {
            continue;
        }
        report.total_fields += 1;

        if !field.balanced {
            report.errors.push(CitationErrorItem {
                field_index: field.index,
                kind,
                para_idx: field.para_idx,
                message: "unbalanced Word field (missing matching <w:fldChar end/>)".to_string(),
                snippet: snippet(field.instr_text.trim()),
            });
            continue;
        }

        match kind {
            CitationKind::ZoteroItem => {
                report.zotero_items += 1;
                let Some(json_part) = extract_zotero_json_slice(&field.instr_text) else {
                    report.errors.push(CitationErrorItem {
                        field_index: field.index,
                        kind,
                        para_idx: field.para_idx,
                        message: "missing JSON payload in ADDIN ZOTERO_ITEM".to_string(),
                        snippet: snippet(field.instr_text.trim()),
                    });
                    continue;
                };
                match serde_json::from_str::<Value>(json_part) {
                    Ok(val) => {
                        if !val.get("citationItems").is_some_and(|v| v.is_array()) {
                            report.errors.push(CitationErrorItem {
                                field_index: field.index,
                                kind,
                                para_idx: field.para_idx,
                                message: "Zotero CSL_CITATION JSON missing 'citationItems' array"
                                    .to_string(),
                                snippet: snippet(json_part),
                            });
                        }
                    }
                    Err(err) => {
                        report.errors.push(CitationErrorItem {
                            field_index: field.index,
                            kind,
                            para_idx: field.para_idx,
                            message: format!("corrupted Zotero CSL_CITATION JSON: {err}"),
                            snippet: snippet(json_part),
                        });
                    }
                }
            }
            CitationKind::ZoteroBibl => {
                report.zotero_bibs += 1;
                let trimmed = field.instr_text.trim();
                if let Some(rest) = trimmed.strip_prefix("ADDIN ZOTERO_BIBL") {
                    let rest = rest.trim();
                    let json_candidate = rest
                        .strip_suffix("CSL_BIBLIOGRAPHY")
                        .map(str::trim)
                        .unwrap_or(rest);
                    if json_candidate.starts_with('{') {
                        if let Err(err) = serde_json::from_str::<Value>(json_candidate) {
                            report.errors.push(CitationErrorItem {
                                field_index: field.index,
                                kind,
                                para_idx: field.para_idx,
                                message: format!("corrupted Zotero BIBL JSON: {err}"),
                                snippet: snippet(json_candidate),
                            });
                        }
                    }
                }
            }
            CitationKind::EndNoteCite => {
                report.endnote_cites += 1;
                match crate::endnote::resolve_endnote_xml_source(
                    &field.instr_text,
                    field.fld_data.as_deref(),
                ) {
                    Ok(Some(xml_part)) if xml_part.trim_start().starts_with('<') => {
                        let mut reader = Reader::from_str(&xml_part);
                        loop {
                            match reader.read_event() {
                                Ok(Event::Eof) => break,
                                Ok(_) => {}
                                Err(err) => {
                                    report.errors.push(CitationErrorItem {
                                        field_index: field.index,
                                        kind,
                                        para_idx: field.para_idx,
                                        message: format!("corrupted EndNote EN.CITE XML: {err}"),
                                        snippet: snippet(&xml_part),
                                    });
                                    break;
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        report.errors.push(CitationErrorItem {
                            field_index: field.index,
                            kind,
                            para_idx: field.para_idx,
                            message: format!("corrupted EndNote EN.CITE XML: {err}"),
                            snippet: snippet(
                                field
                                    .fld_data
                                    .as_deref()
                                    .unwrap_or(field.instr_text.trim()),
                            ),
                        });
                    }
                }
            }
            CitationKind::EndNoteReflist => {
                report.endnote_cites += 1;
            }
            CitationKind::MendeleyLegacy => {
                report.mendeley_cites += 1;
                let trimmed = field.instr_text.trim();
                if let Some(json_part) = trimmed.strip_prefix("ADDIN CSL_CITATION").map(str::trim) {
                    if let Err(err) = serde_json::from_str::<Value>(json_part) {
                        report.errors.push(CitationErrorItem {
                            field_index: field.index,
                            kind,
                            para_idx: field.para_idx,
                            message: format!("corrupted Mendeley CSL_CITATION JSON: {err}"),
                            snippet: snippet(json_part),
                        });
                    }
                }
            }
            CitationKind::NoteExpressRef | CitationKind::NoteExpressBib => {
                report.noteexpress_cites += 1;
            }
            CitationKind::MendeleySdt | CitationKind::WordBuiltIn | CitationKind::OtherField => {}
        }
    }

    report
}
