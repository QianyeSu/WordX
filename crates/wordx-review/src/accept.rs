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

/// Summary returned by `accept_all_revisions` and `accept_revisions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptReport {
    pub ins_unwrapped: usize,
    pub del_removed: usize,
    pub prop_changes_removed: usize,
    pub comments_stripped: usize,
    pub hazards: Vec<AcceptHazard>,
}

/// Summary returned by `reject_revisions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RejectReport {
    pub ins_removed: usize,
    pub del_restored: usize,
    pub prop_changes_removed: usize,
    pub hazards: Vec<AcceptHazard>,
}

/// Metadata for a single `<w:ins>` or `<w:del>` Track Changes entry in `word/document.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionEntry {
    pub id: String,
    pub kind: String,
    pub author: String,
    pub date: String,
    pub para_idx: Option<usize>,
    pub text: String,
}

/// Filter selecting Track Changes revisions by `w:id` and/or `w:author`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionFilter {
    pub ids: Vec<String>,
    pub author: Option<String>,
}

impl RevisionFilter {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.author.is_none()
    }

    pub fn matches(&self, id: &str, author: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        let id_ok = self.ids.is_empty() || self.ids.iter().any(|x| x == id);
        let author_ok = self.author.as_deref().is_none_or(|a| a == author);
        id_ok && author_ok
    }
}

const PROP_CHANGE_TAGS: &[&[u8]] = &[
    b"w:rPrChange",
    b"w:pPrChange",
    b"w:sectPrChange",
    b"w:tblPrChange",
    b"w:tcPrChange",
    b"w:trPrChange",
];

fn extract_rev_attrs(e: &quick_xml::events::BytesStart<'_>) -> (String, String, String) {
    let mut id = String::new();
    let mut author = String::new();
    let mut date = String::new();
    for attr in e.attributes().flatten() {
        let v = String::from_utf8_lossy(&attr.value).into_owned();
        match attr.key.as_ref() {
            b"w:id" => id = v,
            b"w:author" => author = v,
            b"w:date" => date = v,
            _ => {}
        }
    }
    (id, author, date)
}

/// Lists all `<w:ins>` and `<w:del>` revisions in `word/document.xml` in document order.
pub fn list_revisions(doc_xml: &str, _index: &DocumentIndex) -> Vec<RevisionEntry> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    struct ActiveRev {
        slot: usize,
        kind: &'static str,
    }

    let mut slots: Vec<Option<RevisionEntry>> = Vec::new();
    let mut rev_stack: Vec<ActiveRev> = Vec::new();
    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut fallback_depth = 0usize;
    let mut prop_depth = 0usize;
    let mut in_wt = false;
    let mut in_del_text = false;

    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    prop_depth += 1;
                    continue;
                }
                if prop_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:p" => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    b"w:ins" | b"w:del" => {
                        let kind = if qn.as_ref() == b"w:ins" { "ins" } else { "del" };
                        let (id, author, date) = extract_rev_attrs(e);
                        let slot = slots.len();
                        slots.push(Some(RevisionEntry {
                            id,
                            kind: kind.to_string(),
                            author,
                            date,
                            para_idx: p_stack.last().copied(),
                            text: String::new(),
                        }));
                        rev_stack.push(ActiveRev { slot, kind });
                    }
                    b"w:t" => in_wt = true,
                    b"w:delText" => in_del_text = true,
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || prop_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:p" => {
                        next_para_idx += 1;
                    }
                    b"w:ins" | b"w:del" => {
                        let kind = if qn.as_ref() == b"w:ins" { "ins" } else { "del" };
                        let (id, author, date) = extract_rev_attrs(e);
                        slots.push(Some(RevisionEntry {
                            id,
                            kind: kind.to_string(),
                            author,
                            date,
                            para_idx: p_stack.last().copied(),
                            text: String::new(),
                        }));
                    }
                    _ => {}
                }
            }
            Event::Text(ref e) => {
                if fallback_depth > 0 || prop_depth > 0 {
                    continue;
                }
                if in_wt {
                    if let Some(active) = rev_stack.iter().rev().find(|r| r.kind == "ins") {
                        if let (Ok(txt), Some(Some(entry))) = (e.unescape(), slots.get_mut(active.slot)) {
                            entry.text.push_str(&txt);
                        }
                    }
                } else if in_del_text {
                    if let Some(active) = rev_stack.iter().rev().find(|r| r.kind == "del") {
                        if let (Ok(txt), Some(Some(entry))) = (e.unescape(), slots.get_mut(active.slot)) {
                            entry.text.push_str(&txt);
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    prop_depth = prop_depth.saturating_sub(1);
                    continue;
                }
                if prop_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:p" => {
                        p_stack.pop();
                    }
                    b"w:ins" => {
                        if let Some(pos) = rev_stack.iter().rposition(|r| r.kind == "ins") {
                            rev_stack.remove(pos);
                        }
                    }
                    b"w:del" => {
                        if let Some(pos) = rev_stack.iter().rposition(|r| r.kind == "del") {
                            rev_stack.remove(pos);
                        }
                    }
                    b"w:t" => in_wt = false,
                    b"w:delText" => in_del_text = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    slots.into_iter().flatten().collect()
}

/// Accepts all Track Changes (`<w:ins>`, `<w:del>`, property change tags) in
/// `word/document.xml` using surgical byte-span patches while preserving all
/// namespaces, citations, equations, and media, and diagnosing orphan math or spacing hazards.
pub fn accept_all_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Result<(String, AcceptReport), ReviewError> {
    accept_revisions_impl(doc_xml, index, None)
}

/// Accepts matching Track Changes (`<w:ins>`, `<w:del>`, property change tags) in
/// `word/document.xml` filtered by `RevisionFilter`. An empty filter matches all revisions.
pub fn accept_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
    filter: &RevisionFilter,
) -> Result<(String, AcceptReport), ReviewError> {
    if filter.is_empty() {
        accept_revisions_impl(doc_xml, index, None)
    } else {
        accept_revisions_impl(doc_xml, index, Some(filter))
    }
}

fn accept_revisions_impl(
    doc_xml: &str,
    _index: &DocumentIndex,
    filter: Option<&RevisionFilter>,
) -> Result<(String, AcceptReport), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut ins_unwrapped = 0usize;
    let mut del_removed = 0usize;
    let mut prop_changes_removed = 0usize;

    let mut fallback_depth = 0usize;
    let mut del_stack: Vec<(usize, bool)> = Vec::new(); // (start, matched)
    let mut del_skip_depth = 0usize;

    let mut prop_stack: Vec<(usize, bool)> = Vec::new(); // (start, matched)
    let mut prop_skip_depth = 0usize;

    let mut ins_open_stack: Vec<(ByteSpan, bool)> = Vec::new(); // (open_tag_span, should_unwrap)

    let matches_filter = |e: &quick_xml::events::BytesStart<'_>| -> bool {
        match filter {
            None => true,
            Some(f) => {
                let (id, author, _) = extract_rev_attrs(e);
                f.matches(&id, &author)
            }
        }
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }

                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    if del_skip_depth == 0 {
                        let matched = prop_stack.is_empty() && matches_filter(e);
                        if matched || prop_skip_depth > 0 {
                            prop_skip_depth += 1;
                        }
                        prop_stack.push((ev_start, matched));
                    }
                    continue;
                }
                if !prop_stack.is_empty() || prop_skip_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:del" {
                    let matched = del_skip_depth == 0 && matches_filter(e);
                    if matched || del_skip_depth > 0 {
                        del_skip_depth += 1;
                    }
                    del_stack.push((ev_start, matched));
                    continue;
                }

                if del_skip_depth > 0 {
                    if qn.as_ref() == b"w:ins" {
                        ins_open_stack.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            false,
                        ));
                    }
                    continue;
                }

                if qn.as_ref() == b"w:ins" {
                    let should_unwrap = matches_filter(e);
                    ins_open_stack.push((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        should_unwrap,
                    ));
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || del_skip_depth > 0 || !prop_stack.is_empty() || prop_skip_depth > 0 {
                    continue;
                }
                if matches!(qn.as_ref(), b"w:ins" | b"w:del") {
                    if matches_filter(e) {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        if qn.as_ref() == b"w:del" {
                            del_removed += 1;
                        }
                    }
                } else if PROP_CHANGE_TAGS.contains(&qn.as_ref()) && matches_filter(e) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    prop_changes_removed += 1;
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }

                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) && del_skip_depth == 0 {
                    if let Some((prop_start, matched)) = prop_stack.pop() {
                        if prop_skip_depth > 0 {
                            prop_skip_depth -= 1;
                        }
                        if matched {
                            patches.delete(ByteSpan {
                                start: prop_start,
                                end: ev_end,
                            });
                            prop_changes_removed += 1;
                        }
                    }
                    continue;
                }
                if !prop_stack.is_empty() || prop_skip_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:del" {
                    if let Some((del_start, matched)) = del_stack.pop() {
                        if del_skip_depth > 0 {
                            del_skip_depth -= 1;
                        }
                        if matched {
                            patches.delete(ByteSpan {
                                start: del_start,
                                end: ev_end,
                            });
                            del_removed += 1;
                        }
                    }
                    continue;
                }

                if qn.as_ref() == b"w:ins" {
                    if let Some((open_span, should_unwrap)) = ins_open_stack.pop() {
                        if should_unwrap && del_skip_depth == 0 {
                            patches.delete(open_span);
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            ins_unwrapped += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let updated = patches.apply(doc_xml)?;
    let hazards = audit_post_revision_hazards(doc_xml, &updated, false)?;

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

/// Rejects matching Track Changes in `word/document.xml` using surgical byte-span patches:
/// removes matching `<w:ins>` blocks (refusing if they directly enclose `<m:oMath>` or
/// protected field/citation markup) and unwraps matching `<w:del>` / `<w:delText>` back to `<w:t>`.
pub fn reject_revisions(
    doc_xml: &str,
    _index: &DocumentIndex,
    filter: &RevisionFilter,
    reject_all: bool,
) -> Result<(String, RejectReport), ReviewError> {
    if !reject_all && filter.is_empty() {
        return Err(ReviewError::Edit(
            "must specify revision ids, author, or reject_all=true".to_string(),
        ));
    }

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut ins_removed = 0usize;
    let mut del_restored = 0usize;

    let mut fallback_depth = 0usize;
    let mut prop_depth = 0usize;
    let mut ins_stack: Vec<(usize, bool, String)> = Vec::new(); // (start, matched, id)
    let mut ins_skip_depth = 0usize;
    let mut del_stack: Vec<(ByteSpan, bool)> = Vec::new(); // (open_span, matched)
    let mut del_unwrap_depth = 0usize;

    let matches_target = |e: &quick_xml::events::BytesStart<'_>| -> (bool, String) {
        let (id, author, _) = extract_rev_attrs(e);
        let matched = reject_all || filter.matches(&id, &author);
        (matched, id)
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    prop_depth += 1;
                    continue;
                }
                if prop_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:ins" {
                    let (m, id) = matches_target(e);
                    let matched = ins_skip_depth == 0 && m;
                    if matched || ins_skip_depth > 0 {
                        ins_skip_depth += 1;
                    }
                    ins_stack.push((ev_start, matched, id));
                    continue;
                }
                if ins_skip_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:del" {
                    let (matched, _) = matches_target(e);
                    if matched {
                        del_unwrap_depth += 1;
                    }
                    del_stack.push((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        matched,
                    ));
                    continue;
                }

                if del_unwrap_depth > 0 {
                    if qn.as_ref() == b"w:delText" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delText".len(),
                            },
                            "<w:t",
                        );
                    } else if qn.as_ref() == b"w:delInstrText" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delInstrText".len(),
                            },
                            "<w:instrText",
                        );
                    }
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || prop_depth > 0 || ins_skip_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:ins" => {
                        let (matched, _) = matches_target(e);
                        if matched {
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            ins_removed += 1;
                        }
                    }
                    b"w:del" => {
                        let (matched, _) = matches_target(e);
                        if matched {
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            del_restored += 1;
                        }
                    }
                    b"w:delText" if del_unwrap_depth > 0 => {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delText".len(),
                            },
                            "<w:t",
                        );
                    }
                    b"w:delInstrText" if del_unwrap_depth > 0 => {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delInstrText".len(),
                            },
                            "<w:instrText",
                        );
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    prop_depth = prop_depth.saturating_sub(1);
                    continue;
                }
                if prop_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:ins" {
                    if let Some((ins_start, matched, id)) = ins_stack.pop() {
                        if ins_skip_depth > 0 {
                            ins_skip_depth -= 1;
                        }
                        if matched {
                            let ins_slice = &doc_xml[ins_start..ev_end];
                            guard_ins_slice(ins_slice, &id)?;
                            patches.delete(ByteSpan {
                                start: ins_start,
                                end: ev_end,
                            });
                            ins_removed += 1;
                        }
                    }
                    continue;
                }
                if ins_skip_depth > 0 {
                    continue;
                }

                if qn.as_ref() == b"w:del" {
                    if let Some((open_span, matched)) = del_stack.pop() {
                        if matched {
                            del_unwrap_depth = del_unwrap_depth.saturating_sub(1);
                            patches.delete(open_span);
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            del_restored += 1;
                        }
                    }
                    continue;
                }

                if del_unwrap_depth > 0 {
                    if qn.as_ref() == b"w:delText" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            "</w:t>",
                        );
                    } else if qn.as_ref() == b"w:delInstrText" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            "</w:instrText>",
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let updated = patches.apply(doc_xml)?;
    let hazards = audit_post_revision_hazards(doc_xml, &updated, true)?;

    Ok((
        updated,
        RejectReport {
            ins_removed,
            del_restored,
            prop_changes_removed: 0,
            hazards,
        },
    ))
}

fn guard_ins_slice(ins_slice: &str, id: &str) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(ins_slice);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event().map_err(|e| ReviewError::Xml(e.to_string()))? {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => match e.name().as_ref() {
                b"m:oMath" | b"m:oMathPara" => {
                    return Err(ReviewError::Edit(format!(
                        "refusing to reject <w:ins> id='{id}' because it contains protected <m:oMath>"
                    )));
                }
                b"w:fldChar" | b"w:fldSimple" | b"w:instrText" => {
                    return Err(ReviewError::Edit(format!(
                        "refusing to reject <w:ins> id='{id}' because it contains protected field/citation markup"
                    )));
                }
                b"w:tag" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"w:val" {
                            let v = String::from_utf8_lossy(&attr.value);
                            if v.contains("ZOTERO") || v.contains("MENDELEY") || v.contains("CITATION") {
                                return Err(ReviewError::Edit(format!(
                                    "refusing to reject <w:ins> id='{id}' because it contains protected citation SDT"
                                )));
                            }
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(())
}

fn audit_post_revision_hazards(
    orig_xml: &str,
    updated: &str,
    is_reject: bool,
) -> Result<Vec<AcceptHazard>, ReviewError> {
    let mut hazards = Vec::new();
    let post_idx = DocumentIndex::parse(updated)?;
    let orig_idx = DocumentIndex::parse(orig_xml)?;
    let verb = if is_reject { "rejecting" } else { "accepting" };

    for p in &post_idx.paragraphs {
        let clean = p.final_text.trim();
        if p.has_math && !clean.chars().any(|c| c.is_alphanumeric()) {
            let had_orig_text = orig_idx.paragraphs.get(p.index).is_some_and(|op| {
                op.has_revisions
                    && if is_reject {
                        !op.final_text.trim().is_empty()
                    } else {
                        !op.original_text.trim().is_empty()
                    }
            });
            if had_orig_text {
                hazards.push(AcceptHazard {
                    code: "H001".to_string(),
                    para_idx: Some(p.index),
                    message: format!(
                        "possible orphan <m:oMath> remaining after {verb} revisions"
                    ),
                    snippet: p.span.slice(updated).chars().take(120).collect(),
                });
            }
        }
        if clean.contains("  ") {
            hazards.push(AcceptHazard {
                code: "H002".to_string(),
                para_idx: Some(p.index),
                message: format!("double space '  ' detected after {verb} revisions"),
                snippet: clean.chars().take(100).collect(),
            });
        }
        if clean.contains(" .") || clean.contains(" ,") || clean.contains(" ;") {
            hazards.push(AcceptHazard {
                code: "H003".to_string(),
                para_idx: Some(p.index),
                message: format!(
                    "stray space before punctuation (' .', ' ,', or ' ;') after {verb} revisions"
                ),
                snippet: clean.chars().take(100).collect(),
            });
        }
    }

    Ok(hazards)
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

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_cite::validate_citations;

    const MULTI_REV_DOC: &str = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" mc:Ignorable="w14" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
        r#"<w:p><w:r><w:t xml:space="preserve">The </w:t></w:r><w:del w:id="1" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:delText xml:space="preserve">old </w:delText></w:r></w:del><w:ins w:id="2" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t xml:space="preserve">new </w:t></w:r></w:ins><w:r><w:t>value.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:rPr><w:ins w:id="3" w:author="Bob" w:date="2026-11-02T00:00:00Z"/></w:rPr></w:pPr><w:ins w:id="4" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:t>Added para</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:del w:id="5" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:delText xml:space="preserve">Keep </w:delText></w:r></w:del><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"</w:body></w:document>"#
    );

    #[test]
    fn lists_revisions_with_metadata_and_para_idx() {
        let idx = DocumentIndex::parse(MULTI_REV_DOC).unwrap();
        let entries = list_revisions(MULTI_REV_DOC, &idx);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].id, "1");
        assert_eq!(entries[0].kind, "del");
        assert_eq!(entries[0].author, "Alice");
        assert_eq!(entries[0].para_idx, Some(0));
        assert_eq!(entries[0].text, "old ");

        assert_eq!(entries[1].id, "2");
        assert_eq!(entries[1].kind, "ins");
        assert_eq!(entries[1].text, "new ");

        assert_eq!(entries[2].id, "3");
        assert_eq!(entries[2].kind, "ins");
        assert_eq!(entries[2].author, "Bob");
        assert_eq!(entries[2].para_idx, Some(1));
        assert_eq!(entries[2].text, "");

        assert_eq!(entries[3].id, "4");
        assert_eq!(entries[3].text, "Added para");

        assert_eq!(entries[4].id, "5");
        assert_eq!(entries[4].para_idx, Some(2));
    }

    #[test]
    fn accept_revisions_filters_by_author_and_id() {
        let idx = DocumentIndex::parse(MULTI_REV_DOC).unwrap();
        let filter_alice = RevisionFilter {
            ids: vec![],
            author: Some("Alice".to_string()),
        };
        let (out1, rep1) = accept_revisions(MULTI_REV_DOC, &idx, &filter_alice).unwrap();
        assert_eq!(rep1.del_removed, 1);
        assert_eq!(rep1.ins_unwrapped, 1);
        let idx1 = DocumentIndex::parse(&out1).unwrap();
        assert_eq!(idx1.paragraphs[0].final_text, "The new value.");
        assert!(!idx1.paragraphs[0].has_revisions);
        // Bob's revisions remain untouched
        assert_eq!(idx1.revision_stats.ins_count, 2);
        assert_eq!(idx1.revision_stats.del_count, 1);

        let filter_id = RevisionFilter {
            ids: vec!["5".to_string()],
            author: None,
        };
        let (out2, rep2) = accept_revisions(&out1, &idx1, &filter_id).unwrap();
        assert_eq!(rep2.del_removed, 1);
        assert!(validate_citations(&out2, &DocumentIndex::parse(&out2).unwrap()).is_ok());
    }

    #[test]
    fn reject_revisions_unwraps_del_and_removes_ins_preserving_citations_and_math() {
        let idx = DocumentIndex::parse(MULTI_REV_DOC).unwrap();
        let empty = RevisionFilter::default();
        assert!(reject_revisions(MULTI_REV_DOC, &idx, &empty, false).is_err());

        let (rejected, rep) = reject_revisions(MULTI_REV_DOC, &idx, &empty, true).unwrap();
        assert_eq!(rep.ins_removed, 3);
        assert_eq!(rep.del_restored, 2);
        assert!(!rejected.contains("<w:ins ") && !rejected.contains("<w:ins>"));
        assert!(!rejected.contains("<w:del ") && !rejected.contains("<w:del>"));
        assert!(!rejected.contains("<w:delText"));

        let idx2 = DocumentIndex::parse(&rejected).unwrap();
        assert_eq!(idx2.revision_stats.ins_count, 0);
        assert_eq!(idx2.revision_stats.del_count, 0);
        assert_eq!(idx2.paragraphs[0].final_text, "The old value.");
        assert_eq!(idx2.paragraphs[2].final_text, "Keep 1");
        assert!(idx2.math_spans[0].span.slice(&rejected).contains("<m:oMath>"));
        assert!(validate_citations(&rejected, &idx2).is_ok());
    }

    #[test]
    fn reject_revisions_guards_protected_ins_and_detects_orphan_math() {
        let doc_math_ins = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:ins w:id="1" w:author="A" w:date="2026-11-01T00:00:00Z"><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:ins></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc_math_ins).unwrap();
        let err = reject_revisions(doc_math_ins, &idx, &RevisionFilter::default(), true);
        assert!(err.is_err());

        let doc_cite_ins = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:ins w:id="2" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN ZOTERO_ITEM </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_c = DocumentIndex::parse(doc_cite_ins).unwrap();
        assert!(reject_revisions(doc_cite_ins, &idx_c, &RevisionFilter::default(), true).is_err());

        let doc_orphan_math = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:ins w:id="3" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:t xml:space="preserve">Inserted text </w:t></w:r></w:ins><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_o = DocumentIndex::parse(doc_orphan_math).unwrap();
        let (_out, rep) =
            reject_revisions(doc_orphan_math, &idx_o, &RevisionFilter::default(), true).unwrap();
        assert!(rep.hazards.iter().any(|h| h.code == "H001"));
    }
}
