use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet};

use crate::ReviewError;

/// Warning or structural hazard detected during simulated or actual revision acceptance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptHazard {
    pub code: String,
    pub para_idx: Option<usize>,
    pub message: String,
    pub snippet: String,
}

/// Summary returned by `accept_all_revisions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptReport {
    pub ins_unwrapped: usize,
    pub del_removed: usize,
    pub prop_changes_removed: usize,
    pub comments_stripped: usize,
    pub hazards: Vec<AcceptHazard>,
}

const PROP_CHANGE_TAGS: &[&[u8]] = &[
    b"w:rPrChange",
    b"w:pPrChange",
    b"w:sectPrChange",
    b"w:tblPrChange",
    b"w:tcPrChange",
    b"w:trPrChange",
];

/// Accepts all Track Changes (`<w:ins>`, `<w:del>`, property change tags) in
/// `word/document.xml` using surgical byte-span patches while preserving all
/// namespaces, citations, equations, and media, and diagnosing orphan math or spacing hazards.
pub fn accept_all_revisions(
    doc_xml: &str,
    _index: &DocumentIndex,
) -> Result<(String, AcceptReport), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut ins_unwrapped = 0usize;
    let mut del_removed = 0usize;
    let mut prop_changes_removed = 0usize;
    let mut hazards = Vec::new();

    let mut del_depth = 0usize;
    let mut del_start = 0usize;

    let mut prop_depth = 0usize;
    let mut prop_start = 0usize;

    let mut ins_open_stack: Vec<(ByteSpan, bool)> = Vec::new(); // (open_tag_span, inside_deleted)
    let mut para_idx: Option<usize> = None;
    let mut next_para_idx = 0usize;
    let mut para_had_del = false;
    let mut para_has_non_del_math = false;
    let mut para_math_snippet = String::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:p" && del_depth == 0 {
                    para_idx = Some(next_para_idx);
                    next_para_idx += 1;
                    para_had_del = false;
                    para_has_non_del_math = false;
                    para_math_snippet.clear();
                }

                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    if del_depth == 0 {
                        if prop_depth == 0 {
                            prop_start = ev_start;
                        }
                        prop_depth += 1;
                    }
                    continue;
                }
                if prop_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:del" {
                    if del_depth == 0 {
                        del_start = ev_start;
                        para_had_del = true;
                    }
                    del_depth += 1;
                    continue;
                }

                if del_depth > 0 {
                    if qn.as_ref() == b"w:ins" {
                        ins_open_stack.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            true,
                        ));
                    }
                    continue;
                }

                if qn.as_ref() == b"w:ins" {
                    ins_open_stack.push((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        false,
                    ));
                } else if matches!(qn.as_ref(), b"m:oMath" | b"m:oMathPara") && !para_has_non_del_math {
                    para_has_non_del_math = true;
                    para_math_snippet = doc_xml[ev_start..ev_end.min(doc_xml.len())].to_string();
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:p" && del_depth == 0 {
                    next_para_idx += 1;
                }
                if del_depth > 0 || prop_depth > 0 {
                    continue;
                }
                if matches!(qn.as_ref(), b"w:ins" | b"w:del") {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    if qn.as_ref() == b"w:del" {
                        del_removed += 1;
                    }
                } else if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    prop_changes_removed += 1;
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) && del_depth == 0 && prop_depth > 0 {
                    prop_depth -= 1;
                    if prop_depth == 0 {
                        patches.delete(ByteSpan {
                            start: prop_start,
                            end: ev_end,
                        });
                        prop_changes_removed += 1;
                    }
                    continue;
                }
                if prop_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:del" && del_depth > 0 {
                    del_depth -= 1;
                    if del_depth == 0 {
                        patches.delete(ByteSpan {
                            start: del_start,
                            end: ev_end,
                        });
                        del_removed += 1;
                    }
                    continue;
                }

                if qn.as_ref() == b"w:ins" {
                    if let Some((open_span, inside_del)) = ins_open_stack.pop() {
                        if !inside_del && del_depth == 0 {
                            patches.delete(open_span);
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            ins_unwrapped += 1;
                        }
                    }
                    continue;
                }

                if qn.as_ref() == b"w:p" && del_depth == 0 {
                    if para_had_del && para_has_non_del_math {
                        // Flag if deletion and math co-occur in case math was meant to be deleted.
                        // Checked further post-accept below.
                    }
                    para_idx = None;
                }
            }
            _ => {}
        }
    }

    let _ = para_idx;
    let updated = patches.apply(doc_xml)?;

    // Post-accept quality & hazard audit on the resulting clean text.
    let post_idx = DocumentIndex::parse(&updated)?;
    let orig_idx = DocumentIndex::parse(doc_xml)?;
    for p in &post_idx.paragraphs {
        let clean = p.final_text.trim();
        if p.has_math && !clean.chars().any(|c| c.is_alphanumeric()) {
            // Check if the pre-accept paragraph had deletions or non-math text.
            let had_orig_text = orig_idx
                .paragraphs
                .get(p.index)
                .is_some_and(|op| op.has_revisions && !op.original_text.trim().is_empty());
            if had_orig_text {
                hazards.push(AcceptHazard {
                    code: "H001".to_string(),
                    para_idx: Some(p.index),
                    message: "possible orphan <m:oMath> remaining after deleting surrounding text".to_string(),
                    snippet: p.span.slice(&updated).chars().take(120).collect(),
                });
            }
        }
        if clean.contains("  ") {
            hazards.push(AcceptHazard {
                code: "H002".to_string(),
                para_idx: Some(p.index),
                message: "double space '  ' detected after accepting revisions".to_string(),
                snippet: clean.chars().take(100).collect(),
            });
        }
        if clean.contains(" .") || clean.contains(" ,") || clean.contains(" ;") {
            hazards.push(AcceptHazard {
                code: "H003".to_string(),
                para_idx: Some(p.index),
                message: "stray space before punctuation (' .', ' ,', or ' ;') after accepting revisions".to_string(),
                snippet: clean.chars().take(100).collect(),
            });
        }
    }

    Ok((
        updated,
        AcceptReport {
            ins_unwrapped,
            del_removed,
            prop_changes_removed,
            comments_stripped: 0,
            hazards,
        },
    ))
}

/// Surgically removes `<w:commentRangeStart/>`, `<w:commentRangeEnd/>`, and
/// `<w:commentReference/>` runs from `word/document.xml` without touching root namespaces.
pub fn strip_comments_from_document_xml(doc_xml: &str) -> Result<(String, usize), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut stripped = 0usize;

    let mut run_start = 0usize;
    let mut in_run = false;
    let mut run_has_comment_ref = false;
    let mut run_has_other_content = false;
    let mut comment_ref_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                b"w:r" => {
                    in_run = true;
                    run_start = ev_start;
                    run_has_comment_ref = false;
                    run_has_other_content = false;
                    comment_ref_span = None;
                }
                b"w:t" | b"w:delText" | b"w:instrText" | b"w:fldChar" | b"w:drawing"
                | b"w:sym" | b"w:tab" | b"w:br" if in_run => {
                    run_has_other_content = true;
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                b"w:commentRangeStart" | b"w:commentRangeEnd" => {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    stripped += 1;
                }
                b"w:commentReference" => {
                    if in_run {
                        run_has_comment_ref = true;
                        comment_ref_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                    stripped += 1;
                }
                b"w:t" | b"w:fldChar" | b"w:drawing" | b"w:sym" | b"w:tab" | b"w:br"
                    if in_run =>
                {
                    run_has_other_content = true;
                }
                _ => {}
            },
            Event::End(ref e) if e.name().as_ref() == b"w:r" => {
                if in_run && run_has_comment_ref {
                    if !run_has_other_content {
                        patches.delete(ByteSpan {
                            start: run_start,
                            end: ev_end,
                        });
                    } else if let Some(sp) = comment_ref_span {
                        patches.delete(sp);
                    }
                }
                in_run = false;
            }
            _ => {}
        }
    }

    let updated = patches.apply(doc_xml)?;
    Ok((updated, stripped))
}

/// Removes `comments*.xml` relationships from `word/_rels/document.xml.rels`.
pub fn strip_comment_entries_from_rels(rels_xml: &str) -> Result<String, ReviewError> {
    strip_empty_tags_matching(rels_xml, b"Relationship", |attrs| {
        attrs.iter().any(|(k, v)| {
            (k == "Target" && v.contains("comments"))
                || (k == "Type" && v.ends_with("/comments"))
        })
    })
}

/// Removes `/word/comments*.xml` overrides from `[Content_Types].xml`.
pub fn strip_comment_entries_from_content_types(ct_xml: &str) -> Result<String, ReviewError> {
    strip_empty_tags_matching(ct_xml, b"Override", |attrs| {
        attrs
            .iter()
            .any(|(k, v)| k == "PartName" && v.contains("comments"))
    })
}

fn strip_empty_tags_matching<F>(xml: &str, tag: &[u8], pred: F) -> Result<String, ReviewError>
where
    F: Fn(&[(String, String)]) -> bool,
{
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if e.name().as_ref() == tag => {
                let attrs: Vec<(String, String)> = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                            String::from_utf8_lossy(&a.value).into_owned(),
                        )
                    })
                    .collect();
                if pred(&attrs) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(xml)?)
}
