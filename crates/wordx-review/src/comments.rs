use std::collections::{HashMap, HashSet};

use chrono::Utc;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, escape_xml_attr, escape_xml_text,
    extract_editable_clusters, space_preserve_attr, verify_well_formed_xml,
};

use crate::edit::{ParaSelector, resolve_paragraph};
use crate::ReviewError;

const COMMENTS_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments";
const COMMENTS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml";
const COMMENTS_EXT_REL_TYPE: &str =
    "http://schemas.microsoft.com/office/2011/relationships/commentsExtended";
const COMMENTS_EXT_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.commentsExtended+xml";
const COMMENTS_IDS_REL_TYPE: &str =
    "http://schemas.microsoft.com/office/2016/09/relationships/commentsIds";
const COMMENTS_IDS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.commentsIds+xml";

/// A single reviewer comment parsed from `word/comments.xml` (optionally enriched
/// with anchored text range and paragraph index from `word/document.xml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentItem {
    pub id: String,
    pub author: String,
    pub date: String,
    pub initials: String,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
    #[serde(default)]
    pub anchored_text: Option<String>,
    #[serde(default)]
    pub para_id: Option<String>,
}

/// Output returned after inserting a comment or reply across OOXML comment parts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddCommentResult {
    pub comment_id: u64,
    pub para_idx: usize,
    pub para_id_hex: String,
    pub durable_id_hex: String,
    pub anchored_text: String,
    pub updated_doc_xml: String,
    pub updated_comments_xml: String,
    pub updated_comments_ext_xml: Option<String>,
    pub updated_comments_ids_xml: Option<String>,
}

/// Parses `word/comments.xml` into structured comments.
pub fn parse_comments(comments_xml: &str) -> Result<Vec<CommentItem>, ReviewError> {
    let mut reader = Reader::from_str(comments_xml);
    reader.config_mut().trim_text(false);

    let mut out = Vec::new();
    let mut current: Option<CommentItem> = None;
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                match qname.as_ref() {
                    b"w:comment" => {
                        let mut item = CommentItem {
                            id: String::new(),
                            author: String::new(),
                            date: String::new(),
                            initials: String::new(),
                            text: String::new(),
                            para_idx: None,
                            anchored_text: None,
                            para_id: None,
                        };
                        for attr in e.attributes().flatten() {
                            let k = attr.key.as_ref();
                            let v = String::from_utf8_lossy(&attr.value).into_owned();
                            match k {
                                b"w:id" => item.id = v,
                                b"w:author" => item.author = v,
                                b"w:date" => item.date = v,
                                b"w:initials" => item.initials = v,
                                _ => {}
                            }
                        }
                        current = Some(item);
                    }
                    b"w:t" => in_text = true,
                    b"w:p" => {
                        if let Some(c) = current.as_mut() {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w14:paraId"
                                    || attr.key.local_name().as_ref() == b"paraId"
                                {
                                    if c.para_id.is_none() {
                                        c.para_id =
                                            Some(String::from_utf8_lossy(&attr.value).into_owned());
                                    }
                                }
                            }
                            if !c.text.is_empty() && !c.text.ends_with('\n') {
                                c.text.push('\n');
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if matches!(e.name().as_ref(), b"w:br" | b"w:cr") {
                    if let Some(c) = current.as_mut() {
                        c.text.push('\n');
                    }
                }
            }
            Ok(Event::Text(ref e)) if in_text => {
                if let Some(c) = current.as_mut() {
                    if let Ok(t) = e.unescape() {
                        c.text.push_str(&t);
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:t" => in_text = false,
                b"w:comment" => {
                    if let Some(mut item) = current.take() {
                        item.text = item.text.trim().to_string();
                        out.push(item);
                    }
                }
                _ => {}
            },
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(out)
}

/// Parses `word/comments.xml` and enriches every item with `para_idx` and the exact
/// anchored text captured between `<w:commentRangeStart w:id="..."/>` and `<w:commentRangeEnd w:id="..."/>`.
pub fn parse_comments_with_anchors(
    comments_xml: &str,
    doc_xml: &str,
) -> Result<Vec<CommentItem>, ReviewError> {
    let mut items = parse_comments(comments_xml)?;
    let anchors = extract_comment_anchors(doc_xml)?;
    for item in &mut items {
        if let Some((para_idx, txt)) = anchors.get(&item.id) {
            item.para_idx = Some(*para_idx);
            item.anchored_text = Some(txt.clone());
        }
    }
    Ok(items)
}

fn extract_comment_anchors(doc_xml: &str) -> Result<HashMap<String, (usize, String)>, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut result: HashMap<String, (usize, String)> = HashMap::new();
    let mut active_ranges: Vec<(String, usize, String)> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut del_depth = 0usize;
    let mut in_text = false;
    let mut fallback_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qn = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if qn == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_str() {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:del" => del_depth += 1,
                    "w:t" => in_text = true,
                    "w:commentRangeStart" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:id" {
                                let id = String::from_utf8_lossy(&attr.value).into_owned();
                                let p_idx = para_stack.last().copied().unwrap_or(0);
                                active_ranges.push((id, p_idx, String::new()));
                            }
                        }
                    }
                    "w:commentRangeEnd" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:id" {
                                let id = String::from_utf8_lossy(&attr.value).into_owned();
                                if let Some(pos) = active_ranges.iter().position(|r| r.0 == id) {
                                    let (_, p_idx, txt) = active_ranges.remove(pos);
                                    result.insert(id, (p_idx, txt));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    b"w:p" => next_para_idx += 1,
                    b"w:commentRangeStart" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:id" {
                                let id = String::from_utf8_lossy(&attr.value).into_owned();
                                let p_idx = para_stack.last().copied().unwrap_or(0);
                                active_ranges.push((id, p_idx, String::new()));
                            }
                        }
                    }
                    b"w:commentRangeEnd" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:id" {
                                let id = String::from_utf8_lossy(&attr.value).into_owned();
                                if let Some(pos) = active_ranges.iter().position(|r| r.0 == id) {
                                    let (_, p_idx, txt) = active_ranges.remove(pos);
                                    result.insert(id, (p_idx, txt));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_text && del_depth == 0 && fallback_depth == 0 => {
                if !active_ranges.is_empty() {
                    if let Ok(t) = e.unescape() {
                        for (_, _, buf) in &mut active_ranges {
                            buf.push_str(&t);
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if qn == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_str() {
                    "w:p" => {
                        para_stack.pop();
                    }
                    "w:del" => del_depth = del_depth.saturating_sub(1),
                    "w:t" => in_text = false,
                    _ => {}
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(result)
}

/// Inserts a reviewer comment (or reply) anchored to `selector` (and optionally a specific
/// `target_text` substring inside that paragraph), creating or updating `word/comments.xml`,
/// `word/commentsExtended.xml` (`w15:commentEx`), and `word/commentsIds.xml` (`w16cid:commentId`).
#[allow(clippy::too_many_arguments)]
pub fn add_comment(
    doc_xml: &str,
    existing_comments_xml: Option<&str>,
    existing_comments_ext_xml: Option<&str>,
    existing_comments_ids_xml: Option<&str>,
    selector: &ParaSelector,
    target_text: Option<&str>,
    comment_text: &str,
    author: &str,
    initials: Option<&str>,
    reply_to_id: Option<&str>,
    date_iso: Option<&str>,
) -> Result<AddCommentResult, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let para = resolve_paragraph(&index, selector)?;

    let existing_comments = match existing_comments_xml {
        Some(cxml) => parse_comments(cxml)?,
        None => Vec::new(),
    };
    let max_comment_id = existing_comments
        .iter()
        .filter_map(|c| c.id.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        .max(
            index
                .comment_refs
                .iter()
                .filter_map(|c| c.id.parse::<u64>().ok())
                .max()
                .unwrap_or(0),
        );
    let comment_id = max_comment_id + 1;

    let parent_para_id = if let Some(rep_id) = reply_to_id {
        let parent = existing_comments
            .iter()
            .find(|c| c.id == rep_id)
            .ok_or_else(|| ReviewError::Edit(format!("reply target comment w:id='{rep_id}' not found")))?;
        parent.para_id.clone()
    } else {
        None
    };

    let mut used_hex: HashSet<String> = existing_comments
        .iter()
        .filter_map(|c| c.para_id.as_ref().map(|s| s.to_ascii_uppercase()))
        .collect();
    for p in &index.paragraphs {
        if let Some(ref pid) = p.para_id {
            used_hex.insert(pid.to_ascii_uppercase());
        }
    }
    if let Some(ext_xml) = existing_comments_ext_xml {
        collect_hex_ids(ext_xml, &mut used_hex);
    }
    if let Some(ids_xml) = existing_comments_ids_xml {
        collect_hex_ids(ids_xml, &mut used_hex);
    }
    let para_id_hex = alloc_unique_hex_id(&mut used_hex, comment_id ^ 0x1A2B_3C4D);
    let durable_id_hex = alloc_unique_hex_id(&mut used_hex, comment_id ^ 0x5E6F_7081);

    let mut patches = PatchSet::new();
    let anchored_text;

    if let Some(needle) = target_text.filter(|s| !s.is_empty()) {
        let clusters = extract_editable_clusters(doc_xml, para.span)?;
        let mut matched = None;
        for c in &clusters {
            if let Some(pos) = c.combined_text.find(needle) {
                matched = Some((c, pos, pos + needle.len()));
                break;
            }
        }
        let (cluster, m_start, m_end) = matched.ok_or_else(|| {
            ReviewError::Edit(format!(
                "comment target '{needle}' not found in p{}",
                para.index
            ))
        })?;

        let mut acc = 0usize;
        let mut run_offsets = Vec::with_capacity(cluster.runs.len());
        for r in &cluster.runs {
            let next = acc + r.text.len();
            run_offsets.push((acc, next));
            acc = next;
        }
        let first_idx = run_offsets.iter().position(|(_, e)| *e > m_start).unwrap();
        let last_idx = run_offsets.iter().rposition(|(s, _)| *s < m_end).unwrap();

        let span = ByteSpan {
            start: cluster.runs[first_idx].run_span.start,
            end: cluster.runs[last_idx].run_span.end,
        };
        let rpr_start = cluster.runs[first_idx].rpr_xml.as_deref().unwrap_or("");
        let rpr_mid = rpr_start;
        let rpr_end = cluster.runs[last_idx].rpr_xml.as_deref().unwrap_or("");

        let lead = &cluster.combined_text[run_offsets[first_idx].0..m_start];
        let mid = &cluster.combined_text[m_start..m_end];
        let tail = &cluster.combined_text[m_end..run_offsets[last_idx].1];

        let mut next_rev_id = index.revision_stats.max_id + 1;
        let mut rebuilt = String::new();
        if !lead.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr_start}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(lead),
                escape_xml_text(lead)
            ));
        }
        if cluster.ins_wrapper.is_some() {
            rebuilt.push_str("</w:ins>");
        }
        rebuilt.push_str(&format!(r#"<w:commentRangeStart w:id="{comment_id}"/>"#));
        if let Some(ref ins) = cluster.ins_wrapper {
            let reopen_mid = crate::track::reopen_ins_tag_with_id(&ins.open_tag, next_rev_id);
            next_rev_id += 1;
            rebuilt.push_str(&reopen_mid);
        }
        rebuilt.push_str(&format!(
            "<w:r>{rpr_mid}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(mid),
            escape_xml_text(mid)
        ));
        if cluster.ins_wrapper.is_some() {
            rebuilt.push_str("</w:ins>");
        }
        rebuilt.push_str(&format!(
            r#"<w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
        ));
        let mut trailing_reopen: Option<String> = None;
        if let Some(ref ins) = cluster.ins_wrapper {
            let reopen_tail = crate::track::reopen_ins_tag_with_id(&ins.open_tag, next_rev_id);
            rebuilt.push_str(&reopen_tail);
            trailing_reopen = Some(reopen_tail);
        }
        if !tail.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr_end}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(tail),
                escape_xml_text(tail)
            ));
            trailing_reopen = None;
        }
        let patch_span = crate::track::finalize_split_ins_patch(
            cluster.ins_wrapper.as_ref(),
            span.start,
            span.end,
            &mut rebuilt,
            trailing_reopen.as_deref(),
        );
        patches.replace(patch_span, rebuilt);
        anchored_text = mid.to_string();
    } else {
        anchored_text = para.final_text.clone();
        let p_xml = para.span.slice(doc_xml);
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            let range_start_offset = para.p_pr_end.unwrap_or_else(|| {
                para.span.start + p_xml.find('>').map(|i| i + 1).unwrap_or(0)
            });
            let range_end_offset = para.span.start + rel_close;
            if range_start_offset == range_end_offset {
                patches.insert_at(
                    range_start_offset,
                    format!(
                        r#"<w:commentRangeStart w:id="{comment_id}"/><w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
                    ),
                );
            } else {
                patches.insert_at(
                    range_start_offset,
                    format!(r#"<w:commentRangeStart w:id="{comment_id}"/>"#),
                );
                patches.insert_at(
                    range_end_offset,
                    format!(
                        r#"<w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
                    ),
                );
            }
        } else {
            // Self-closing empty <w:p/> -> expand cleanly
            patches.replace(
                para.span,
                format!(
                    r#"<w:p><w:commentRangeStart w:id="{comment_id}"/><w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r></w:p>"#
                ),
            );
        }
    }

    let updated_doc_xml = patches.apply(doc_xml)?;

    let date = date_iso
        .map(str::to_string)
        .unwrap_or_else(|| Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string());
    let init = initials
        .map(str::to_string)
        .unwrap_or_else(|| derive_initials(author));

    let comment_el = format!(
        r#"<w:comment w:id="{comment_id}" w:author="{}" w:date="{}" w:initials="{}"><w:p w14:paraId="{para_id_hex}"><w:r><w:t{}>{}</w:t></w:r></w:p></w:comment>"#,
        escape_xml_attr(author),
        escape_xml_attr(&date),
        escape_xml_attr(&init),
        space_preserve_attr(comment_text),
        escape_xml_text(comment_text)
    );

    let updated_comments_xml = if let Some(existing) = existing_comments_xml {
        let patched_root = ensure_w14_ns_on_comments(existing);
        insert_before_closing_or_expand(
            &patched_root,
            "</w:comments>",
            "<w:comments",
            &comment_el,
            "word/comments.xml",
        )?
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">{comment_el}</w:comments>"#
        );
        verify_well_formed_xml(&created)?;
        created
    };

    let parent_attr = parent_para_id
        .as_deref()
        .map(|pid| format!(r#" w15:paraIdParent="{}""#, escape_xml_attr(pid)))
        .unwrap_or_default();
    let ext_entry = format!(
        r#"<w15:commentEx w15:paraId="{para_id_hex}"{parent_attr} w15:done="0"/>"#
    );
    let updated_comments_ext_xml = if let Some(ext_xml) = existing_comments_ext_xml {
        let out = insert_before_closing_or_expand(
            ext_xml,
            "</w15:commentsEx>",
            "<w15:commentsEx",
            &ext_entry,
            "word/commentsExtended.xml",
        )?;
        Some(out)
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w15">{ext_entry}</w15:commentsEx>"#
        );
        verify_well_formed_xml(&created)?;
        Some(created)
    };

    let ids_entry = format!(
        r#"<w16cid:commentId w16cid:paraId="{para_id_hex}" w16cid:durableId="{durable_id_hex}"/>"#
    );
    let updated_comments_ids_xml = if let Some(ids_xml) = existing_comments_ids_xml {
        let out = insert_before_closing_or_expand(
            ids_xml,
            "</w16cid:commentsIds>",
            "<w16cid:commentsIds",
            &ids_entry,
            "word/commentsIds.xml",
        )?;
        Some(out)
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w16cid:commentsIds xmlns:w16cid="http://schemas.microsoft.com/office/word/2016/wordml/cid" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w16cid">{ids_entry}</w16cid:commentsIds>"#
        );
        verify_well_formed_xml(&created)?;
        Some(created)
    };

    Ok(AddCommentResult {
        comment_id,
        para_idx: para.index,
        para_id_hex,
        durable_id_hex,
        anchored_text,
        updated_doc_xml,
        updated_comments_xml,
        updated_comments_ext_xml,
        updated_comments_ids_xml,
    })
}

/// Toggles `w15:done="1"` / `"0"` on the `w15:commentEx` entry in `word/commentsExtended.xml`
/// matching the comment's `w14:paraId` in `word/comments.xml`.
pub fn resolve_comment(
    comments_xml: &str,
    comments_ext_xml: &str,
    comment_id: &str,
    done: bool,
) -> Result<(String, bool), ReviewError> {
    let comments = parse_comments(comments_xml)?;
    let target = comments
        .iter()
        .find(|c| c.id == comment_id)
        .ok_or_else(|| ReviewError::Edit(format!("comment w:id='{comment_id}' not found")))?;
    let para_id = target.para_id.as_deref().ok_or_else(|| {
        ReviewError::Edit(format!(
            "comment w:id='{comment_id}' has no w14:paraId in word/comments.xml"
        ))
    })?;

    let desired_done = if done { "1" } else { "0" };
    let mut reader = Reader::from_str(comments_ext_xml);
    reader.config_mut().trim_text(false);

    let mut matched_span: Option<ByteSpan> = None;
    let mut matched_self_closing = true;
    let mut attrs: Vec<(String, String)> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e) => {
                if e.local_name().as_ref() == b"commentEx" {
                    let mut entry_attrs = Vec::new();
                    let mut entry_para_id = None;
                    for attr in e.attributes().flatten() {
                        let k = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                        let v = attr
                            .unescape_value()
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| {
                                String::from_utf8_lossy(&attr.value).into_owned()
                            });
                        if attr.key.local_name().as_ref() == b"paraId" {
                            entry_para_id = Some(v.clone());
                        }
                        entry_attrs.push((k, v));
                    }
                    if entry_para_id
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case(para_id))
                    {
                        matched_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        matched_self_closing = matches!(ev, Event::Empty(_));
                        attrs = entry_attrs;
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    let span = matched_span.ok_or_else(|| {
        ReviewError::Edit(format!(
            "commentEx entry for paraId '{para_id}' (comment w:id='{comment_id}') not found in word/commentsExtended.xml"
        ))
    })?;

    let existing_done = attrs
        .iter()
        .find(|(k, _)| k == "w15:done" || k.ends_with(":done") || k == "done")
        .map(|(_, v)| v.as_str());
    if existing_done == Some(desired_done) {
        return Ok((comments_ext_xml.to_string(), false));
    }

    let mut replaced_done = false;
    let mut rebuilt = String::from("<w15:commentEx");
    for (k, v) in &attrs {
        let val = if k == "w15:done" || k.ends_with(":done") || k == "done" {
            replaced_done = true;
            desired_done
        } else {
            v.as_str()
        };
        rebuilt.push_str(&format!(r#" {k}="{}""#, escape_xml_attr(val)));
    }
    if !replaced_done {
        rebuilt.push_str(&format!(r#" w15:done="{desired_done}""#));
    }
    if matched_self_closing {
        rebuilt.push_str("/>");
    } else {
        rebuilt.push('>');
    }

    let mut patches = PatchSet::new();
    patches.replace(span, rebuilt);
    let updated = patches.apply(comments_ext_xml)?;
    Ok((updated, true))
}

/// Ensures `[Content_Types].xml` idempotently declares `/word/comments.xml`,
/// `/word/commentsExtended.xml`, and `/word/commentsIds.xml`.
pub fn ensure_comments_in_content_types(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    let mut existing_parts: HashSet<String> = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Override" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"PartName" {
                            existing_parts
                                .insert(String::from_utf8_lossy(&attr.value).into_owned());
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let required = [
        ("/word/comments.xml", COMMENTS_CONTENT_TYPE),
        ("/word/commentsExtended.xml", COMMENTS_EXT_CONTENT_TYPE),
        ("/word/commentsIds.xml", COMMENTS_IDS_CONTENT_TYPE),
    ];

    let mut additions = String::new();
    for (part, ctype) in required {
        if !existing_parts.contains(part) {
            additions.push_str(&format!(
                r#"<Override PartName="{part}" ContentType="{ctype}"/>"#
            ));
        }
    }

    if additions.is_empty() {
        return Ok((ct_xml.to_string(), false));
    }

    let out = insert_before_closing_or_expand(
        ct_xml,
        "</Types>",
        "<Types",
        &additions,
        "[Content_Types].xml",
    )?;
    Ok((out, true))
}

/// Ensures `word/_rels/document.xml.rels` idempotently links `comments.xml`,
/// `commentsExtended.xml`, and `commentsIds.xml`.
pub fn ensure_comments_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    let mut existing_targets: HashSet<String> = HashSet::new();
    let mut existing_types: HashSet<String> = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    for attr in e.attributes().flatten() {
                        let val = String::from_utf8_lossy(&attr.value).into_owned();
                        match attr.key.as_ref() {
                            b"Id" => {
                                if let Some(num) = val.strip_prefix("rId").and_then(|s| s.parse().ok())
                                {
                                    max_id = max_id.max(num);
                                }
                            }
                            b"Target" => {
                                existing_targets.insert(val);
                            }
                            b"Type" => {
                                existing_types.insert(val);
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let required = [
        ("comments.xml", COMMENTS_REL_TYPE),
        ("commentsExtended.xml", COMMENTS_EXT_REL_TYPE),
        ("commentsIds.xml", COMMENTS_IDS_REL_TYPE),
    ];

    let mut additions = String::new();
    let mut next_id = max_id + 1;
    for (target, rel_type) in required {
        let already = existing_types.contains(rel_type)
            || existing_targets
                .iter()
                .any(|t| t == target || t == &format!("/word/{target}") || t.ends_with(&format!("/{target}")));
        if !already {
            additions.push_str(&format!(
                r#"<Relationship Id="rId{next_id}" Type="{rel_type}" Target="{target}"/>"#
            ));
            next_id += 1;
        }
    }

    if additions.is_empty() {
        return Ok((rels_xml.to_string(), false));
    }

    let out = insert_before_closing_or_expand(
        rels_xml,
        "</Relationships>",
        "<Relationships",
        &additions,
        "word/_rels/document.xml.rels",
    )?;
    Ok((out, true))
}

fn insert_before_closing_or_expand(
    xml: &str,
    close_tag: &str,
    open_prefix: &str,
    fragment: &str,
    part_label: &str,
) -> Result<String, ReviewError> {
    let mut patches = PatchSet::new();
    if let Some(close) = xml.rfind(close_tag) {
        patches.insert_at(close, fragment);
        return Ok(patches.apply(xml)?);
    }
    if let Some(open_pos) = xml.find(open_prefix) {
        if let Some(rel_end) = xml[open_pos..].find("/>") {
            let slash_pos = open_pos + rel_end;
            let tag_name = close_tag.trim_start_matches("</").trim_end_matches('>');
            patches.replace(
                ByteSpan {
                    start: slash_pos,
                    end: slash_pos + 2,
                },
                format!(">{fragment}</{tag_name}>"),
            );
            return Ok(patches.apply(xml)?);
        }
    }
    Err(ReviewError::Xml(format!(
        "missing {close_tag} in {part_label}"
    )))
}

fn collect_hex_ids(xml: &str, used_hex: &mut HashSet<String>) {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                for attr in e.attributes().flatten() {
                    let lname = attr.key.local_name();
                    if matches!(lname.as_ref(), b"paraId" | b"paraIdParent" | b"durableId") {
                        used_hex.insert(
                            String::from_utf8_lossy(&attr.value).to_ascii_uppercase(),
                        );
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
}

fn ensure_w14_ns_on_comments(comments_xml: &str) -> String {
    if comments_xml.contains("xmlns:w14=") {
        return comments_xml.to_string();
    }
    if let Some(pos) = comments_xml.find("<w:comments") {
        let rest = &comments_xml[pos..];
        if let Some(gt) = rest.find('>') {
            let mut ins = pos + gt;
            if ins > pos && comments_xml.as_bytes()[ins - 1] == b'/' {
                ins -= 1;
            }
            let mut out = String::with_capacity(comments_xml.len() + 64);
            out.push_str(&comments_xml[..ins]);
            out.push_str(r#" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml""#);
            out.push_str(&comments_xml[ins..]);
            return out;
        }
    }
    comments_xml.to_string()
}

fn alloc_unique_hex_id(used: &mut HashSet<String>, seed_hint: u64) -> String {
    let mut seed = (seed_hint.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1) & 0x7FFF_FFFF;
    loop {
        let cand = format!("{seed:08X}");
        if used.insert(cand.clone()) {
            return cand;
        }
        seed = (seed.wrapping_add(17)) & 0x7FFF_FFFF;
    }
}

fn derive_initials(author: &str) -> String {
    let chars: String = author
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(3)
        .collect();
    if chars.is_empty() {
        "W".to_string()
    } else {
        chars
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_comment_with_target_anchor_and_extended_ids_and_reads_anchor() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>The tropical circulation weakens steadily.</w:t></w:r></w:p></w:body></w:document>"#;
        let ext = r#"<?xml version="1.0" encoding="UTF-8"?><w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"></w15:commentsEx>"#;
        let ids = r#"<?xml version="1.0" encoding="UTF-8"?><w16cid:commentsIds xmlns:w16cid="http://schemas.microsoft.com/office/word/2016/wordml/cid"></w16cid:commentsIds>"#;

        let res = add_comment(
            doc,
            None,
            Some(ext),
            Some(ids),
            &ParaSelector::Index(0),
            Some("tropical circulation"),
            "Define latitude bounds clearly.",
            "Reviewer 2",
            None,
            None,
            Some("2026-11-30T00:00:00Z"),
        )
        .unwrap();

        assert_eq!(res.comment_id, 1);
        assert_eq!(res.anchored_text, "tropical circulation");
        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_comments_xml).unwrap();
        assert!(res
            .updated_comments_ext_xml
            .as_deref()
            .unwrap()
            .contains(&res.para_id_hex));
        assert!(res
            .updated_comments_ids_xml
            .as_deref()
            .unwrap()
            .contains(&res.durable_id_hex));

        let parsed =
            parse_comments_with_anchors(&res.updated_comments_xml, &res.updated_doc_xml).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].para_idx, Some(0));
        assert_eq!(parsed[0].anchored_text.as_deref(), Some("tropical circulation"));
    }

    #[test]
    fn creates_comments_ext_and_ids_from_scratch_and_supports_threaded_reply_and_resolve() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First sentence here.</w:t></w:r></w:p></w:body></w:document>"#;

        let res1 = add_comment(
            doc,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            Some("First sentence"),
            "Parent comment.",
            "Reviewer 1",
            None,
            None,
            Some("2026-11-30T00:00:00Z"),
        )
        .unwrap();

        let ext1 = res1.updated_comments_ext_xml.as_deref().unwrap();
        let ids1 = res1.updated_comments_ids_xml.as_deref().unwrap();
        verify_well_formed_xml(ext1).unwrap();
        verify_well_formed_xml(ids1).unwrap();
        assert!(ext1.contains("<w15:commentsEx"));
        assert!(ext1.contains(&format!(r#"w15:paraId="{}""#, res1.para_id_hex)));
        assert!(ext1.contains(r#"w15:done="0""#));
        assert!(ids1.contains("<w16cid:commentsIds"));
        assert!(ids1.contains(&format!(r#"w16cid:durableId="{}""#, res1.durable_id_hex)));

        let res2 = add_comment(
            &res1.updated_doc_xml,
            Some(&res1.updated_comments_xml),
            Some(ext1),
            Some(ids1),
            &ParaSelector::Index(0),
            Some("First sentence"),
            "Threaded reply.",
            "Author",
            None,
            Some("1"),
            Some("2026-11-30T01:00:00Z"),
        )
        .unwrap();

        let ext2 = res2.updated_comments_ext_xml.as_deref().unwrap();
        assert!(ext2.contains(&format!(r#"w15:paraIdParent="{}""#, res1.para_id_hex)));

        let (resolved_ext, changed) =
            resolve_comment(&res2.updated_comments_xml, ext2, "1", true).unwrap();
        assert!(changed);
        assert!(resolved_ext.contains(&format!(
            r#"w15:paraId="{}" w15:done="1""#,
            res1.para_id_hex
        )));

        // Idempotent when already resolved
        let (_, changed_again) =
            resolve_comment(&res2.updated_comments_xml, &resolved_ext, "1", true).unwrap();
        assert!(!changed_again);

        // Reopen back to done="0"
        let (reopened_ext, changed_reopen) =
            resolve_comment(&res2.updated_comments_xml, &resolved_ext, "1", false).unwrap();
        assert!(changed_reopen);
        assert!(reopened_ext.contains(&format!(
            r#"w15:paraId="{}" w15:done="0""#,
            res1.para_id_hex
        )));
    }

    #[test]
    fn content_types_and_rels_idempotently_register_all_three_comment_parts() {
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let (ct1, changed1) = ensure_comments_in_content_types(ct).unwrap();
        assert!(changed1);
        assert!(ct1.contains("/word/comments.xml"));
        assert!(ct1.contains("/word/commentsExtended.xml"));
        assert!(ct1.contains("/word/commentsIds.xml"));
        let (ct2, changed2) = ensure_comments_in_content_types(&ct1).unwrap();
        assert!(!changed2);
        assert_eq!(ct1, ct2);

        // Partial existing (/word/comments.xml present, ext/ids missing)
        let partial_ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/></Types>"#;
        let (ct3, changed3) = ensure_comments_in_content_types(partial_ct).unwrap();
        assert!(changed3);
        assert_eq!(ct3.matches("/word/comments.xml").count(), 1);
        assert!(ct3.contains("/word/commentsExtended.xml"));
        assert!(ct3.contains("/word/commentsIds.xml"));

        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
        let (rels1, rchanged1) = ensure_comments_in_rels(rels).unwrap();
        assert!(rchanged1);
        assert!(rels1.contains(r#"Id="rId2""#));
        assert!(rels1.contains(r#"Target="comments.xml""#));
        assert!(rels1.contains(r#"Id="rId3""#));
        assert!(rels1.contains(r#"Target="commentsExtended.xml""#));
        assert!(rels1.contains(r#"Id="rId4""#));
        assert!(rels1.contains(r#"Target="commentsIds.xml""#));
        let (rels2, rchanged2) = ensure_comments_in_rels(&rels1).unwrap();
        assert!(!rchanged2);
        assert_eq!(rels1, rels2);
    }
}
