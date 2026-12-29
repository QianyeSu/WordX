use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, escape_xml_attr, extract_editable_clusters_with_context,
};

use crate::ReviewError;
use crate::comments::find_open_tag_end;
use crate::edit::{ParaSelector, resolve_paragraph};

/// A Word bookmark (`<w:bookmarkStart>` .. `<w:bookmarkEnd>`) parsed from `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookmarkInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub start_para: Option<usize>,
    #[serde(default)]
    pub end_para: Option<usize>,
    pub paired: bool,
}

/// Output returned after inserting a bookmark.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddBookmarkResult {
    pub id: String,
    pub name: String,
    pub para_idx: usize,
    pub updated_doc_xml: String,
}

/// Summary returned after deleting a bookmark by name or ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteBookmarkResult {
    pub removed_starts: usize,
    pub removed_ends: usize,
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub updated_doc_xml: String,
}

/// Structural integrity issue detected on `<w:bookmarkStart>` / `<w:bookmarkEnd>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookmarkIssue {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub para_idx: Option<usize>,
    pub message: String,
}

fn is_internal_bookmark(name: &str) -> bool {
    name.starts_with("_GoBack") || name.starts_with("_Ref")
}

/// Lists bookmarks in `word/document.xml` (filtering `_GoBack` and `_Ref*` unless
/// `include_internal` is `true`).
pub fn list_bookmarks(
    doc_xml: &str,
    include_internal: bool,
) -> Result<Vec<BookmarkInfo>, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut out: Vec<BookmarkInfo> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut fallback_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:bookmarkStart" => {
                        if let (Some(id), Some(name)) = (
                            wordx_span::attr_value_lossy(e, "w:id"),
                            wordx_span::attr_value_lossy(e, "w:name"),
                        ) {
                            out.push(BookmarkInfo {
                                id,
                                name,
                                start_para: para_stack.last().copied(),
                                end_para: None,
                                paired: false,
                            });
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id") {
                            let cur_p = para_stack.last().copied();
                            if let Some(bm) = out.iter_mut().rev().find(|b| b.id == id && !b.paired)
                            {
                                bm.end_para = cur_p;
                                bm.paired = true;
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
                    "w:p" => next_para_idx += 1,
                    "w:bookmarkStart" => {
                        if let (Some(id), Some(name)) = (
                            wordx_span::attr_value_lossy(e, "w:id"),
                            wordx_span::attr_value_lossy(e, "w:name"),
                        ) {
                            out.push(BookmarkInfo {
                                id,
                                name,
                                start_para: para_stack.last().copied(),
                                end_para: None,
                                paired: false,
                            });
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id") {
                            let cur_p = para_stack.last().copied();
                            if let Some(bm) = out.iter_mut().rev().find(|b| b.id == id && !b.paired)
                            {
                                bm.end_para = cur_p;
                                bm.paired = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:p" {
                    para_stack.pop();
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    if !include_internal {
        out.retain(|b| !is_internal_bookmark(&b.name));
    }
    Ok(out)
}

/// Inserts a valid `<w:bookmarkStart w:id="..." w:name="..."/>` + `<w:bookmarkEnd w:id="..."/>`
/// pair around `target_text` (or the full paragraph when `target_text` is `None`) using a
/// collision-free `w:id` and `PatchSet`.
pub fn add_bookmark(
    doc_xml: &str,
    selector: &ParaSelector,
    name: &str,
    target_text: Option<&str>,
) -> Result<AddBookmarkResult, ReviewError> {
    let clean_name = name.trim();
    if clean_name.is_empty() || clean_name.chars().any(char::is_whitespace) {
        return Err(ReviewError::Edit(
            "bookmark name cannot be empty or contain whitespace".into(),
        ));
    }

    let index = DocumentIndex::parse(doc_xml)?;
    let clean_lower = clean_name.to_lowercase();
    if index
        .bookmarks
        .iter()
        .any(|b| b.name.to_lowercase() == clean_lower)
    {
        return Err(ReviewError::Edit(format!(
            "bookmark '{clean_name}' already exists in document"
        )));
    }

    let para = resolve_paragraph(&index, selector)?;
    let next_id = alloc_next_bookmark_id(doc_xml)?;
    let id_str = next_id.to_string();
    let esc_name = escape_xml_attr(clean_name);

    let mut patches = PatchSet::new();
    if let Some(needle) = target_text.filter(|s| !s.is_empty()) {
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;
        let mut matched = None;
        for c in &clusters {
            if let Some(pos) = c.combined_text.find(needle) {
                matched = Some((c, pos, pos + needle.len()));
                break;
            }
        }
        let (cluster, m_start, m_end) = matched.ok_or_else(|| {
            ReviewError::Edit(format!(
                "bookmark target '{needle}' not found in p{}",
                para.index
            ))
        })?;

        let run_offsets = crate::track::cluster_run_offsets(cluster);
        let start_marker = format!(r#"<w:bookmarkStart w:id="{id_str}" w:name="{esc_name}"/>"#);
        let end_marker = format!(r#"<w:bookmarkEnd w:id="{id_str}"/>"#);
        let (patch_span, rebuilt) = crate::track::build_wrapped_cluster_marker_patch(
            cluster,
            &run_offsets,
            m_start,
            m_end,
            &start_marker,
            &end_marker,
            index.revision_stats.max_id + 1,
        );
        patches.replace(patch_span, rebuilt);
    } else {
        let p_xml = para.span.slice(doc_xml);
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            let start_offset = para.p_pr_end.unwrap_or_else(|| {
                para.span.start + find_open_tag_end(p_xml).map(|i| i + 1).unwrap_or(0)
            });
            let end_offset = para.span.start + rel_close;
            if start_offset == end_offset {
                patches.insert_at(
                    start_offset,
                    format!(
                        r#"<w:bookmarkStart w:id="{id_str}" w:name="{esc_name}"/><w:bookmarkEnd w:id="{id_str}"/>"#
                    ),
                );
            } else {
                patches.insert_at(
                    start_offset,
                    format!(r#"<w:bookmarkStart w:id="{id_str}" w:name="{esc_name}"/>"#),
                );
                patches.insert_at(end_offset, format!(r#"<w:bookmarkEnd w:id="{id_str}"/>"#));
            }
        } else if let Some(self_close) = p_xml.rfind("/>") {
            let prefix = &p_xml[..self_close];
            patches.replace(
                para.span,
                format!(
                    r#"{prefix}><w:bookmarkStart w:id="{id_str}" w:name="{esc_name}"/><w:bookmarkEnd w:id="{id_str}"/></w:p>"#
                ),
            );
        } else {
            return Err(ReviewError::Xml("malformed <w:p> element".into()));
        }
    }

    let updated_doc_xml = patches.apply(doc_xml)?;
    Ok(AddBookmarkResult {
        id: id_str,
        name: clean_name.to_string(),
        para_idx: para.index,
        updated_doc_xml,
    })
}

/// Removes matching `<w:bookmarkStart>` and `<w:bookmarkEnd>` markers by `--name` or `--id`
/// via `PatchSet`.
pub fn delete_bookmark(
    doc_xml: &str,
    name: Option<&str>,
    id: Option<&str>,
) -> Result<DeleteBookmarkResult, ReviewError> {
    let target_name = name.map(str::trim).filter(|s| !s.is_empty());
    let target_id = id.map(str::trim).filter(|s| !s.is_empty());
    if target_name.is_none() && target_id.is_none() {
        return Err(ReviewError::Edit(
            "must specify --name or --id to delete a bookmark".into(),
        ));
    }

    struct BmMarker {
        is_start: bool,
        id: String,
        name: Option<String>,
        span: ByteSpan,
    }

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut markers = Vec::new();
    let mut fallback_depth = 0usize;
    let mut open_start: Option<(usize, String, Option<String>)> = None;
    let mut open_end: Option<(usize, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:bookmarkStart" => {
                        if let Some(bm_id) = wordx_span::attr_value_lossy(e, "w:id") {
                            open_start = Some((
                                ev_start,
                                bm_id.trim().to_string(),
                                wordx_span::attr_value_lossy(e, "w:name"),
                            ));
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some(bm_id) = wordx_span::attr_value_lossy(e, "w:id") {
                            open_end = Some((ev_start, bm_id.trim().to_string()));
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:bookmarkStart" => {
                        if let Some(bm_id) = wordx_span::attr_value_lossy(e, "w:id") {
                            markers.push(BmMarker {
                                is_start: true,
                                id: bm_id.trim().to_string(),
                                name: wordx_span::attr_value_lossy(e, "w:name"),
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                            });
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some(bm_id) = wordx_span::attr_value_lossy(e, "w:id") {
                            markers.push(BmMarker {
                                is_start: false,
                                id: bm_id.trim().to_string(),
                                name: None,
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                            });
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:bookmarkStart" => {
                        if let Some((start, bm_id, bm_name)) = open_start.take() {
                            markers.push(BmMarker {
                                is_start: true,
                                id: bm_id,
                                name: bm_name,
                                span: ByteSpan { start, end: ev_end },
                            });
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some((start, bm_id)) = open_end.take() {
                            markers.push(BmMarker {
                                is_start: false,
                                id: bm_id,
                                name: None,
                                span: ByteSpan { start, end: ev_end },
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let mut matched_ids: HashSet<String> = HashSet::new();
    let mut matched_names: Vec<String> = Vec::new();
    if let Some(n) = target_name {
        for m in &markers {
            if m.is_start && m.name.as_deref() == Some(n) {
                if target_id.is_none_or(|tid| tid == m.id) {
                    matched_ids.insert(m.id.clone());
                    if !matched_names.iter().any(|x| x == n) {
                        matched_names.push(n.to_string());
                    }
                }
            }
        }
    } else if let Some(tid) = target_id {
        matched_ids.insert(tid.to_string());
        for m in &markers {
            if m.is_start && m.id == tid {
                if let Some(ref n) = m.name {
                    if !matched_names.iter().any(|x| x == n) {
                        matched_names.push(n.clone());
                    }
                }
            }
        }
    }

    let mut delete_marker = vec![false; markers.len()];
    let mut surviving_starts: HashMap<String, usize> = HashMap::new();
    let mut total_ends: HashMap<String, usize> = HashMap::new();

    for (idx, m) in markers.iter().enumerate() {
        if m.is_start {
            let is_target = matched_ids.contains(&m.id)
                && target_name.is_none_or(|n| m.name.as_deref() == Some(n));
            if is_target {
                delete_marker[idx] = true;
            } else {
                *surviving_starts.entry(m.id.clone()).or_insert(0) += 1;
            }
        } else {
            *total_ends.entry(m.id.clone()).or_insert(0) += 1;
        }
    }

    let mut excess_ends: HashMap<String, usize> = HashMap::new();
    for id in &matched_ids {
        let ends = total_ends.get(id).copied().unwrap_or(0);
        let surv = surviving_starts.get(id).copied().unwrap_or(0);
        if ends > surv {
            excess_ends.insert(id.clone(), ends - surv);
        }
    }

    let mut open_stacks: HashMap<String, Vec<bool>> = HashMap::new();
    for (idx, m) in markers.iter().enumerate() {
        if !matched_ids.contains(&m.id) {
            continue;
        }
        if m.is_start {
            open_stacks
                .entry(m.id.clone())
                .or_default()
                .push(delete_marker[idx]);
        } else {
            let rem = excess_ends.get_mut(&m.id);
            if rem.as_deref().copied().unwrap_or(0) > 0 {
                let paired_deleted = open_stacks
                    .get_mut(&m.id)
                    .and_then(|st| {
                        st.iter()
                            .rposition(|&d| d)
                            .map(|pos| st.remove(pos))
                            .or_else(|| st.pop())
                    })
                    .unwrap_or(true);
                if paired_deleted || surviving_starts.get(&m.id).copied().unwrap_or(0) == 0 {
                    delete_marker[idx] = true;
                    if let Some(r) = rem {
                        *r = r.saturating_sub(1);
                    }
                }
            }
        }
    }

    // Fallback pass if any excess_ends remain (e.g. unpaired end before deleted start)
    for (idx, m) in markers.iter().enumerate() {
        if !m.is_start && !delete_marker[idx] && matched_ids.contains(&m.id) {
            if let Some(r) = excess_ends.get_mut(&m.id)
                && *r > 0
            {
                delete_marker[idx] = true;
                *r -= 1;
            }
        }
    }

    let mut patches = PatchSet::new();
    let mut removed_starts = 0usize;
    let mut removed_ends = 0usize;
    let mut deleted_ids: Vec<String> = Vec::new();

    for (idx, m) in markers.iter().enumerate() {
        if delete_marker[idx] {
            if m.is_start {
                removed_starts += 1;
            } else {
                removed_ends += 1;
            }
            if !deleted_ids.iter().any(|x| x == &m.id) {
                deleted_ids.push(m.id.clone());
            }
            patches.delete(m.span);
        }
    }

    if patches.is_empty() {
        return Err(ReviewError::Edit(format!(
            "bookmark not found (name={target_name:?}, id={target_id:?})"
        )));
    }

    let updated_doc_xml = patches.apply(doc_xml)?;
    Ok(DeleteBookmarkResult {
        removed_starts,
        removed_ends,
        ids: deleted_ids,
        names: matched_names,
        updated_doc_xml,
    })
}

/// Validates structural integrity of `<w:bookmarkStart>` and `<w:bookmarkEnd>` markers,
/// flagging unpaired starts, unpaired ends, and duplicate `<w:bookmarkStart w:id="..."/>` IDs.
pub fn validate_bookmarks(doc_xml: &str) -> Vec<BookmarkIssue> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut issues = Vec::new();
    let mut seen_start_ids: HashSet<String> = HashSet::new();
    let mut open_starts: Vec<(String, Option<String>, Option<usize>)> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut fallback_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:bookmarkStart" => validate_handle_start(
                        e,
                        para_stack.last().copied(),
                        &mut seen_start_ids,
                        &mut open_starts,
                        &mut issues,
                    ),
                    "w:bookmarkEnd" => validate_handle_end(
                        e,
                        para_stack.last().copied(),
                        &mut open_starts,
                        &mut issues,
                    ),
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:bookmarkStart" => validate_handle_start(
                        e,
                        para_stack.last().copied(),
                        &mut seen_start_ids,
                        &mut open_starts,
                        &mut issues,
                    ),
                    "w:bookmarkEnd" => validate_handle_end(
                        e,
                        para_stack.last().copied(),
                        &mut open_starts,
                        &mut issues,
                    ),
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:p" {
                    para_stack.pop();
                }
            }
            _ => {}
        }
    }

    for (id, name, para_idx) in open_starts {
        let name_suffix = name
            .as_deref()
            .map(|n| format!(" name='{n}'"))
            .unwrap_or_default();
        issues.push(BookmarkIssue {
            kind: "unpaired_start".to_string(),
            id: id.clone(),
            name,
            para_idx,
            message: format!(
                "unpaired <w:bookmarkStart w:id='{id}'{name_suffix}/> without matching <w:bookmarkEnd>"
            ),
        });
    }

    issues
}

fn validate_handle_start(
    e: &quick_xml::events::BytesStart<'_>,
    cur_p: Option<usize>,
    seen_start_ids: &mut HashSet<String>,
    open_starts: &mut Vec<(String, Option<String>, Option<usize>)>,
    issues: &mut Vec<BookmarkIssue>,
) {
    let Some(id) = wordx_span::attr_value_lossy(e, "w:id") else {
        return;
    };
    let name = wordx_span::attr_value_lossy(e, "w:name");
    if !seen_start_ids.insert(id.clone()) {
        issues.push(BookmarkIssue {
            kind: "duplicate_id".to_string(),
            id: id.clone(),
            name: name.clone(),
            para_idx: cur_p,
            message: format!("duplicate <w:bookmarkStart w:id='{id}'/>"),
        });
    }
    open_starts.push((id, name, cur_p));
}

fn validate_handle_end(
    e: &quick_xml::events::BytesStart<'_>,
    cur_p: Option<usize>,
    open_starts: &mut Vec<(String, Option<String>, Option<usize>)>,
    issues: &mut Vec<BookmarkIssue>,
) {
    let Some(id) = wordx_span::attr_value_lossy(e, "w:id") else {
        return;
    };
    if let Some(pos) = open_starts.iter().rposition(|(sid, _, _)| *sid == id) {
        open_starts.remove(pos);
    } else {
        issues.push(BookmarkIssue {
            kind: "unpaired_end".to_string(),
            id: id.clone(),
            name: None,
            para_idx: cur_p,
            message: format!(
                "unpaired <w:bookmarkEnd w:id='{id}'/> without matching <w:bookmarkStart>"
            ),
        });
    }
}

fn alloc_next_bookmark_id(doc_xml: &str) -> Result<u64, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    let mut max_id = 0u64;
    let mut saw_any = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if matches!(e.name().as_ref(), "w:bookmarkStart" | "w:bookmarkEnd") =>
            {
                if let Some(val) = wordx_span::attr_value_lossy(e, "w:id") {
                    if let Ok(n) = val.trim().parse::<u64>() {
                        max_id = max_id.max(n);
                        saw_any = true;
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(if saw_any { max_id + 1 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_adds_deletes_and_validates_bookmarks() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:bookmarkStart w:id="0" w:name="_GoBack"/><w:bookmarkEnd w:id="0"/><w:r><w:t>Intro paragraph here.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Results section text.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        assert!(list_bookmarks(doc, false).unwrap().is_empty());
        let all = list_bookmarks(doc, true).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "_GoBack");
        assert!(validate_bookmarks(doc).is_empty());

        let added = add_bookmark(
            doc,
            &ParaSelector::Index(1),
            "SecResults",
            Some("Results section"),
        )
        .unwrap();
        assert_eq!(added.id, "1");
        assert_eq!(added.para_idx, 1);
        assert!(validate_bookmarks(&added.updated_doc_xml).is_empty());

        let listed = list_bookmarks(&added.updated_doc_xml, false).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "SecResults");
        assert_eq!(listed[0].start_para, Some(1));
        assert_eq!(listed[0].end_para, Some(1));
        assert!(listed[0].paired);

        let deleted = delete_bookmark(&added.updated_doc_xml, Some("SecResults"), None).unwrap();
        assert_eq!(deleted.removed_starts, 1);
        assert_eq!(deleted.removed_ends, 1);
        assert!(
            list_bookmarks(&deleted.updated_doc_xml, false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn validate_bookmarks_catches_unpaired_and_duplicate_ids() {
        let bad_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:bookmarkStart w:id="5" w:name="BmA"/><w:bookmarkStart w:id="5" w:name="BmDup"/><w:r><w:t>Hi</w:t></w:r><w:bookmarkEnd w:id="5"/></w:p>"#,
            r#"<w:p><w:bookmarkEnd w:id="99"/></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let issues = validate_bookmarks(bad_doc);
        let kinds: Vec<&str> = issues.iter().map(|i| i.kind.as_str()).collect();
        assert!(kinds.contains(&"duplicate_id"), "{issues:?}");
        assert!(kinds.contains(&"unpaired_start"), "{issues:?}");
        assert!(kinds.contains(&"unpaired_end"), "{issues:?}");
    }

    #[test]
    fn add_bookmark_inside_ins_avoids_empty_shells_and_duplicate_rev_ids() {
        let doc_full = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:ins w:id="4" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t>hello</w:t></w:r></w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let res_full =
            add_bookmark(doc_full, &ParaSelector::Index(0), "BmFull", Some("hello")).unwrap();
        crate::track::assert_clean_ins_xml(&res_full.updated_doc_xml, "bookmarks_full");
        assert!(validate_bookmarks(&res_full.updated_doc_xml).is_empty());

        let doc_mid = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:ins w:id="4" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t>alpha beta gamma</w:t></w:r></w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let res_mid =
            add_bookmark(doc_mid, &ParaSelector::Index(0), "BmMid", Some("beta")).unwrap();
        let idx_mid = crate::track::assert_clean_ins_xml(&res_mid.updated_doc_xml, "bookmarks_mid");
        assert_eq!(idx_mid.revision_stats.ins_count, 3);
        assert!(validate_bookmarks(&res_mid.updated_doc_xml).is_empty());

        let doc_multi = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:ins w:id="4" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t xml:space="preserve">first </w:t></w:r><w:r><w:t>second</w:t></w:r></w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let res_first = add_bookmark(
            doc_multi,
            &ParaSelector::Index(0),
            "BmFirst",
            Some("first "),
        )
        .unwrap();
        crate::track::assert_clean_ins_xml(&res_first.updated_doc_xml, "bookmarks_first");

        let res_second = add_bookmark(
            doc_multi,
            &ParaSelector::Index(0),
            "BmSecond",
            Some("second"),
        )
        .unwrap();
        crate::track::assert_clean_ins_xml(&res_second.updated_doc_xml, "bookmarks_second");
    }

    #[test]
    fn add_bookmark_preserves_multi_run_formatting() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve"> italic</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mono</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p><w:ins w:id="3" w:author="Alice" w:date="2026-12-01T00:00:00Z">"#,
            r#"<w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r>"#,
            r#"</w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let res0 = add_bookmark(
            doc,
            &ParaSelector::Index(0),
            "BmStyled",
            Some("ee bold italic2 mo"),
        )
        .unwrap();
        assert!(validate_bookmarks(&res0.updated_doc_xml).is_empty());
        assert!(
            res0.updated_doc_xml
                .contains(r#"<w:r><w:t>S</w:t></w:r><w:bookmarkStart"#)
        );
        assert!(
            res0.updated_doc_xml
                .contains(r#"<w:r><w:t xml:space="preserve">ee </w:t></w:r>"#)
        );
        assert!(
            res0.updated_doc_xml
                .contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#)
        );
        assert!(res0.updated_doc_xml.contains(
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve"> italic</w:t></w:r>"#
        ));
        assert!(res0.updated_doc_xml.contains(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#
        ));
        assert!(res0.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mo</w:t></w:r><w:bookmarkEnd"#));
        assert!(res0.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t>no</w:t></w:r>"#));

        let res1 = add_bookmark(
            &res0.updated_doc_xml,
            &ParaSelector::Index(1),
            "BmInsStyled",
            Some("See bold*"),
        )
        .unwrap();
        crate::track::assert_clean_ins_xml(&res1.updated_doc_xml, "bookmarks_multi_ins");
        assert!(validate_bookmarks(&res1.updated_doc_xml).is_empty());
        assert!(res1.updated_doc_xml.contains(r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r></w:ins><w:bookmarkEnd"#));
    }
}
