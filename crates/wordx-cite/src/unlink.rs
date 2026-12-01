use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet};

use crate::CiteError;
use crate::detect::{CitationKind, classify_instr};

/// Filter specifying which citation manager fields should be converted to static text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlinkScope {
    All,
    Zotero,
    EndNote,
    Mendeley,
    NoteExpress,
}

impl UnlinkScope {
    pub fn matches(self, kind: CitationKind) -> bool {
        match self {
            Self::All => kind.is_citation_or_bib(),
            Self::Zotero => matches!(kind, CitationKind::ZoteroItem | CitationKind::ZoteroBibl),
            Self::EndNote => matches!(
                kind,
                CitationKind::EndNoteCite | CitationKind::EndNoteReflist
            ),
            Self::Mendeley => {
                matches!(
                    kind,
                    CitationKind::MendeleyLegacy | CitationKind::MendeleySdt
                )
            }
            Self::NoteExpress => matches!(
                kind,
                CitationKind::NoteExpressRef | CitationKind::NoteExpressBib
            ),
        }
    }
}

/// Summary of unlinked fields/controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlinkReport {
    pub fields_unlinked: usize,
    pub sdt_unlinked: usize,
}

/// Surgically unlinks live citation/bibliography fields into static formatted runs
/// (preserving superscripts and paragraph styling 1:1) using descending byte spans.
pub fn unlink_citations(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
) -> Result<(String, UnlinkReport), CiteError> {
    let mut patches = PatchSet::new();
    let mut fields_unlinked = 0usize;
    let mut sdt_unlinked = 0usize;

    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !scope.matches(kind) {
            continue;
        }
        if !field.balanced {
            return Err(CiteError::UnbalancedField(field.index));
        }
        match (field.separate_run_span, field.end_run_span) {
            (Some(sep), Some(end)) => {
                // Delete [begin .. separate] and [end], preserving display runs intact.
                patches.delete(ByteSpan {
                    start: field.begin_run_span.start,
                    end: sep.end,
                });
                patches.delete(end);
                fields_unlinked += 1;
            }
            (None, Some(_)) => {
                patches.delete(field.full_span);
                fields_unlinked += 1;
            }
            _ => return Err(CiteError::UnbalancedField(field.index)),
        }
    }

    if scope.matches(CitationKind::MendeleySdt) {
        for sdt_span in &index.sdt_citation_spans {
            let slice = sdt_span.slice(xml);
            if let Some(inner) = extract_sdt_content(slice) {
                patches.replace(*sdt_span, inner);
                sdt_unlinked += 1;
            }
        }
    }

    let updated = patches.apply(xml)?;
    Ok((
        updated,
        UnlinkReport {
            fields_unlinked,
            sdt_unlinked,
        },
    ))
}

fn extract_sdt_content(sdt_xml: &str) -> Option<String> {
    let open = sdt_xml.find("<w:sdtContent")?;
    let gt = sdt_xml[open..].find('>')? + open + 1;
    let close = sdt_xml.rfind("</w:sdtContent>")?;
    if gt <= close {
        Some(sdt_xml[gt..close].to_string())
    } else {
        None
    }
}
