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
        .filter_map(|c| c.para_id.clone())
        .collect();
    for p in &index.paragraphs {
        if let Some(ref pid) = p.para_id {
            used_hex.insert(pid.to_ascii_uppercase());
        }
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
            rebuilt.push_str(&ins.open_tag);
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
        if let Some(ref ins) = cluster.ins_wrapper {
            rebuilt.push_str(&ins.open_tag);
        }
        if !tail.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr_end}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(tail),
                escape_xml_text(tail)
            ));
        }
        patches.replace(span, rebuilt);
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
        let close = patched_root
            .rfind("</w:comments>")
            .ok_or_else(|| ReviewError::Xml("missing </w:comments> in word/comments.xml".into()))?;
        let mut out = String::with_capacity(patched_root.len() + comment_el.len());
        out.push_str(&patched_root[..close]);
        out.push_str(&comment_el);
        out.push_str(&patched_root[close..]);
        verify_well_formed_xml(&out)?;
        out
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">{comment_el}</w:comments>"#
        );
        verify_well_formed_xml(&created)?;
        created
    };

    let updated_comments_ext_xml = if let Some(ext_xml) = existing_comments_ext_xml {
        let parent_attr = parent_para_id
            .as_deref()
            .map(|pid| format!(r#" w15:paraIdParent="{}""#, escape_xml_attr(pid)))
            .unwrap_or_default();
        let entry = format!(
            r#"<w15:commentEx w15:paraId="{para_id_hex}"{parent_attr} w15:done="0"/>"#
        );
        let close = ext_xml.rfind("</w15:commentsEx>").ok_or_else(|| {
            ReviewError::Xml("missing </w15:commentsEx> in word/commentsExtended.xml".into())
        })?;
        let mut out = String::with_capacity(ext_xml.len() + entry.len());
        out.push_str(&ext_xml[..close]);
        out.push_str(&entry);
        out.push_str(&ext_xml[close..]);
        verify_well_formed_xml(&out)?;
        Some(out)
    } else {
        None
    };

    let updated_comments_ids_xml = if let Some(ids_xml) = existing_comments_ids_xml {
        let entry = format!(
            r#"<w16cid:commentId w16cid:paraId="{para_id_hex}" w16cid:durableId="{durable_id_hex}"/>"#
        );
        let close = ids_xml.rfind("</w16cid:commentsIds>").ok_or_else(|| {
            ReviewError::Xml("missing </w16cid:commentsIds> in word/commentsIds.xml".into())
        })?;
        let mut out = String::with_capacity(ids_xml.len() + entry.len());
        out.push_str(&ids_xml[..close]);
        out.push_str(&entry);
        out.push_str(&ids_xml[close..]);
        verify_well_formed_xml(&out)?;
        Some(out)
    } else {
        None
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

/// Ensures `[Content_Types].xml` declares `/word/comments.xml`.
pub fn ensure_comments_in_content_types(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    if ct_xml.contains("/word/comments.xml") {
        return Ok((ct_xml.to_string(), false));
    }
    let tag = format!(
        r#"<Override PartName="/word/comments.xml" ContentType="{COMMENTS_CONTENT_TYPE}"/>"#
    );
    let close = ct_xml
        .rfind("</Types>")
        .ok_or_else(|| ReviewError::Xml("missing </Types> in [Content_Types].xml".into()))?;
    let mut out = String::with_capacity(ct_xml.len() + tag.len());
    out.push_str(&ct_xml[..close]);
    out.push_str(&tag);
    out.push_str(&ct_xml[close..]);
    verify_well_formed_xml(&out)?;
    Ok((out, true))
}

/// Ensures `word/_rels/document.xml.rels` links `comments.xml`.
pub fn ensure_comments_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    if rels_xml.contains("comments.xml") || rels_xml.contains(COMMENTS_REL_TYPE) {
        return Ok((rels_xml.to_string(), false));
    }
    let mut reader = Reader::from_str(rels_xml);
    let mut max_id = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"Id" {
                            let val = String::from_utf8_lossy(&attr.value);
                            if let Some(num) = val.strip_prefix("rId").and_then(|s| s.parse().ok())
                            {
                                max_id = max_id.max(num);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    let tag = format!(
        r#"<Relationship Id="rId{}" Type="{COMMENTS_REL_TYPE}" Target="comments.xml"/>"#,
        max_id + 1
    );
    let close = rels_xml
        .rfind("</Relationships>")
        .ok_or_else(|| ReviewError::Xml("missing </Relationships>".into()))?;
    let mut out = String::with_capacity(rels_xml.len() + tag.len());
    out.push_str(&rels_xml[..close]);
    out.push_str(&tag);
    out.push_str(&rels_xml[close..]);
    verify_well_formed_xml(&out)?;
    Ok((out, true))
}

fn ensure_w14_ns_on_comments(comments_xml: &str) -> String {
    if comments_xml.contains("xmlns:w14=") {
        return comments_xml.to_string();
    }
    if let Some(pos) = comments_xml.find("<w:comments") {
        let rest = &comments_xml[pos..];
        if let Some(gt) = rest.find('>') {
            let ins = pos + gt;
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
}
