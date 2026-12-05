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
    #[serde(default)]
    pub endnote_bibs: usize,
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
        endnote_bibs: 0,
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
                    Ok(Some(xml_part)) => {
                        if let Err(msg) = crate::endnote::validate_endnote_xml_body(&xml_part) {
                            report.errors.push(CitationErrorItem {
                                field_index: field.index,
                                kind,
                                para_idx: field.para_idx,
                                message: msg,
                                snippet: snippet(&xml_part),
                            });
                        }
                    }
                    Ok(None) => {
                        report.errors.push(CitationErrorItem {
                            field_index: field.index,
                            kind,
                            para_idx: field.para_idx,
                            message: "missing EndNote EN.CITE XML payload (empty instrText and no <w:fldData>)"
                                .to_string(),
                            snippet: snippet(field.instr_text.trim()),
                        });
                    }
                    Err(err) => {
                        report.errors.push(CitationErrorItem {
                            field_index: field.index,
                            kind,
                            para_idx: field.para_idx,
                            message: format!("corrupted EndNote EN.CITE XML: {err}"),
                            snippet: snippet(
                                field.fld_data.as_deref().unwrap_or(field.instr_text.trim()),
                            ),
                        });
                    }
                }
            }
            CitationKind::EndNoteReflist => {
                report.endnote_bibs += 1;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_323_rejects_corrupted_truncated_empty_endnote_and_separates_endnote_bibs() {
        let valid_b64 = "PEVuZE5vdGU+PENpdGU+PEF1dGhvcj5TbWl0aDwvQXV0aG9yPjxZZWFyPjIwMjQ8L1llYXI+PC9DaXRlPjwvRW5kTm90ZT4=";
        let doc = format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                // 0: non-XML payload
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE CORRUPT_NON_XML </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                // 1: truncated unclosed XML
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Broken </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                // 2: empty ADDIN EN.CITE.DATA with no fldData
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE.DATA </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                // 3: valid ADDIN EN.CITE.DATA with fldData
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"><w:fldData>{b64}</w:fldData></w:fldChar></w:r><w:r><w:instrText> ADDIN EN.CITE.DATA </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Smith, 2024)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                // 4: EN.REFLIST bibliography container
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Smith (2024)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            b64 = valid_b64
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let rep = validate_citations(&doc, &idx);
        assert!(!rep.is_ok());
        assert_eq!(rep.endnote_cites, 4);
        assert_eq!(rep.endnote_bibs, 1);
        assert_eq!(rep.errors.len(), 3, "errors: {:?}", rep.errors);
        assert_eq!(rep.errors[0].field_index, 0);
        assert_eq!(rep.errors[1].field_index, 1);
        assert_eq!(rep.errors[2].field_index, 2);
    }
}
