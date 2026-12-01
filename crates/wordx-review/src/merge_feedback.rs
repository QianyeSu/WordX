use std::collections::{BTreeMap, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, ParagraphSpan, PatchSet, escape_xml_attr, escape_xml_text,
    space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::accept::strip_comments_from_document_xml;
use crate::comments::{
    alloc_unique_hex_id, collect_hex_ids, derive_initials, ensure_comments_in_content_types,
    ensure_comments_in_rels, ensure_w14_ns_on_comments, insert_before_closing_or_expand,
    parse_comments, parse_comments_full,
};
use crate::merge::{MergePackageRead, MergePackageWrite, is_revision_id_element};
use crate::sanitize::scan_tag_attributes;

/// Options controlling 3-way co-author feedback merging.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeFeedbackOptions {
    /// When `true`, only import non-duplicate comments without splicing Track Changes or prose.
    pub comments_only: bool,
}

/// Describes a paragraph edited concurrently in both `--into` and `--from` relative to `--base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeConflictItem {
    pub para_idx: usize,
    pub para_id: Option<String>,
    pub base_text: String,
    pub into_text: String,
    pub from_text: String,
    pub from_authors: Vec<String>,
}

/// Summary returned by [`merge_coauthor_feedback`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeFeedbackReport {
    pub merged_paragraphs: usize,
    pub conflicts: Vec<MergeConflictItem>,
    pub comments_imported: usize,
    pub comments_skipped_duplicate: usize,
}

/// Performs a 3-way non-conflicting merge of co-author Track Changes and comments from `from_pkg`
/// onto `into_pkg` using `base_pkg` as the common ancestor.
pub fn merge_coauthor_feedback<R1, B, R2>(
    base_pkg: &R1,
    into_pkg: &mut B,
    from_pkg: &R2,
    opts: &MergeFeedbackOptions,
) -> Result<MergeFeedbackReport, ReviewError>
where
    R1: MergePackageRead,
    B: MergePackageWrite,
    R2: MergePackageRead,
{
    let base_doc_xml = base_pkg.read_part_string("word/document.xml")?;
    let mut into_doc_xml = into_pkg.read_part_string("word/document.xml")?;
    let from_doc_xml = from_pkg.read_part_string("word/document.xml")?;

    let base_idx = DocumentIndex::parse(&base_doc_xml)?;
    let into_idx = DocumentIndex::parse(&into_doc_xml)?;
    let from_idx = DocumentIndex::parse(&from_doc_xml)?;

    let base_to_into = align_base_to_target(&base_idx.paragraphs, &into_idx.paragraphs);
    let base_to_from = align_base_to_target(&base_idx.paragraphs, &from_idx.paragraphs);

    let mut from_to_into_para: HashMap<usize, usize> = HashMap::new();
    for (opt_i, opt_f) in base_to_into.iter().zip(base_to_from.iter()) {
        if let (Some(i_idx), Some(f_idx)) = (*opt_i, *opt_f) {
            from_to_into_para.insert(f_idx, i_idx);
        }
    }
    // Also align any remaining paragraphs with matching w14:paraId directly between from and into
    // (e.g., if both co-authors edited a file without matching base entry).
    let used_into: HashSet<usize> = from_to_into_para.values().copied().collect();
    let mut into_by_pid: HashMap<String, usize> = HashMap::new();
    for p in &into_idx.paragraphs {
        if !used_into.contains(&p.index) {
            if let Some(pid) = norm_para_id(p.para_id.as_deref()) {
                into_by_pid.entry(pid).or_insert(p.index);
            }
        }
    }
    for p in &from_idx.paragraphs {
        if !from_to_into_para.contains_key(&p.index) {
            if let Some(pid) = norm_para_id(p.para_id.as_deref()) {
                if let Some(i_idx) = into_by_pid.remove(&pid) {
                    from_to_into_para.insert(p.index, i_idx);
                }
            }
        }
    }

    let mut report = MergeFeedbackReport::default();
    let mut doc_changed = false;
    let mut reanchor_into_comments: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    if !opts.comments_only {
        let mut next_rev_id = into_idx.revision_stats.max_id;
        let mut used_doc_para_ids: HashSet<String> = into_idx
            .paragraphs
            .iter()
            .filter_map(|p| norm_para_id(p.para_id.as_deref()))
            .collect();
        let mut doc_patches = PatchSet::new();

        for (b_i, base_p) in base_idx.paragraphs.iter().enumerate() {
            let (Some(i_i), Some(f_i)) = (base_to_into[b_i], base_to_from[b_i]) else {
                continue;
            };
            let into_p = &into_idx.paragraphs[i_i];
            let from_p = &from_idx.paragraphs[f_i];

            let into_changed = para_changed(&base_doc_xml, base_p, &into_doc_xml, into_p)?;
            let from_changed = para_changed(&base_doc_xml, base_p, &from_doc_xml, from_p)?;

            if !from_changed {
                continue;
            }

            if into_changed {
                let from_p_xml = from_p.span.slice(&from_doc_xml);
                report.conflicts.push(MergeConflictItem {
                    para_idx: into_p.index,
                    para_id: into_p.para_id.clone().or_else(|| base_p.para_id.clone()),
                    base_text: base_p.final_text.clone(),
                    into_text: into_p.final_text.clone(),
                    from_text: from_p.final_text.clone(),
                    from_authors: extract_revision_authors(from_p_xml)?,
                });
            } else {
                let into_p_xml = into_p.span.slice(&into_doc_xml);
                let surviving_cids = collect_comment_ids_in_xml(into_p_xml)?;
                if !surviving_cids.is_empty() {
                    reanchor_into_comments.insert(into_p.index, surviving_cids);
                }

                let from_p_xml = from_p.span.slice(&from_doc_xml);
                let into_pid_upper = norm_para_id(into_p.para_id.as_deref());
                let prepared = prepare_spliced_paragraph(
                    from_p_xml,
                    into_p.para_id.as_deref(),
                    into_pid_upper.as_deref(),
                    &mut used_doc_para_ids,
                    &mut next_rev_id,
                )?;
                doc_patches.replace(into_p.span, prepared);
                report.merged_paragraphs += 1;
            }
        }

        if report.merged_paragraphs > 0 {
            into_doc_xml = doc_patches.apply(&into_doc_xml)?;
            verify_well_formed_xml(&into_doc_xml)?;
            doc_changed = true;
        }
    }

    let (into_doc_after_comments, imported, skipped) = import_non_duplicate_comments(
        into_pkg,
        from_pkg,
        &mut into_doc_xml,
        &from_doc_xml,
        &from_idx,
        &from_to_into_para,
        &reanchor_into_comments,
    )?;
    report.comments_imported = imported;
    report.comments_skipped_duplicate = skipped;

    if into_doc_after_comments {
        verify_well_formed_xml(&into_doc_xml)?;
        doc_changed = true;
    }

    if doc_changed {
        into_pkg.set_part_string("word/document.xml", &into_doc_xml);
    }

    Ok(report)
}

fn norm_para_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_uppercase())
    }
}

fn norm_text_fp(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn align_base_to_target(base: &[ParagraphSpan], target: &[ParagraphSpan]) -> Vec<Option<usize>> {
    let mut map: Vec<Option<usize>> = vec![None; base.len()];
    let mut used_target = vec![false; target.len()];

    // Pass 1: primary alignment by w14:paraId (case-insensitive).
    for (b_i, bp) in base.iter().enumerate() {
        let Some(b_pid) = norm_para_id(bp.para_id.as_deref()) else {
            continue;
        };
        if let Some(t_i) = target.iter().enumerate().find_map(|(idx, tp)| {
            if !used_target[idx] && norm_para_id(tp.para_id.as_deref()).as_deref() == Some(&b_pid) {
                Some(idx)
            } else {
                None
            }
        }) {
            map[b_i] = Some(t_i);
            used_target[t_i] = true;
        }
    }

    // Pass 2: fallback by normalized final/original text fingerprint when paraId differs or is absent.
    let target_fps: Vec<(String, String)> = target
        .iter()
        .map(|tp| {
            (
                norm_text_fp(&tp.final_text),
                norm_text_fp(&tp.original_text),
            )
        })
        .collect();

    for (b_i, bp) in base.iter().enumerate() {
        if map[b_i].is_some() {
            continue;
        }
        let b_final = norm_text_fp(&bp.final_text);
        let b_orig = norm_text_fp(&bp.original_text);
        if b_final.is_empty() && b_orig.is_empty() {
            continue;
        }

        let mut best: Option<(u8, usize, usize)> = None;
        for (t_i, (t_final, t_orig)) in target_fps.iter().enumerate() {
            if used_target[t_i] {
                continue;
            }
            let tier = if !b_final.is_empty() && *t_final == b_final {
                Some(0u8)
            } else if !b_final.is_empty() && *t_orig == b_final {
                Some(1u8)
            } else if !b_orig.is_empty() && *t_final == b_orig {
                Some(2u8)
            } else if !b_orig.is_empty() && *t_orig == b_orig {
                Some(3u8)
            } else {
                None
            };
            if let Some(tier_rank) = tier {
                let dist = b_i.abs_diff(t_i);
                let cand = (tier_rank, dist, t_i);
                if best.is_none_or(|cur| cand < cur) {
                    best = Some(cand);
                }
            }
        }
        if let Some((_, _, t_i)) = best {
            map[b_i] = Some(t_i);
            used_target[t_i] = true;
        }
    }

    // Pass 3: align isolated 1-to-1 gaps between matched anchors when neither paragraph has w14:paraId
    // (handles synthetic plain-text edits made without Track Changes or w14:paraId).
    let mut b_cursor = 0usize;
    let mut t_cursor = 0usize;
    let mut anchors: Vec<(usize, usize)> = map
        .iter()
        .enumerate()
        .filter_map(|(b_i, opt_t)| opt_t.map(|t_i| (b_i, t_i)))
        .collect();
    anchors.push((base.len(), target.len()));

    for (next_b, next_t) in anchors {
        if next_b == b_cursor + 1
            && next_t == t_cursor + 1
            && !used_target[t_cursor]
            && map[b_cursor].is_none()
            && norm_para_id(base[b_cursor].para_id.as_deref()).is_none()
            && norm_para_id(target[t_cursor].para_id.as_deref()).is_none()
        {
            map[b_cursor] = Some(t_cursor);
            used_target[t_cursor] = true;
        }
        b_cursor = next_b + 1;
        t_cursor = next_t + 1;
    }

    map
}

fn para_changed(
    base_doc_xml: &str,
    base_p: &ParagraphSpan,
    cand_doc_xml: &str,
    cand_p: &ParagraphSpan,
) -> Result<bool, ReviewError> {
    if base_p.final_text != cand_p.final_text
        || base_p.original_text != cand_p.original_text
        || base_p.has_revisions != cand_p.has_revisions
    {
        return Ok(true);
    }
    let base_norm = normalized_para_signature(base_p.span.slice(base_doc_xml))?;
    let cand_norm = normalized_para_signature(cand_p.span.slice(cand_doc_xml))?;
    Ok(base_norm != cand_norm)
}

fn normalized_para_signature(para_xml: &str) -> Result<String, ReviewError> {
    let (stripped, _) = strip_comments_from_document_xml(para_xml)?;
    let mut reader = Reader::from_str(&stripped);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(_) | Event::Empty(_) => {
                let tag = &stripped[ev_start..ev_end];
                for attr in scan_tag_attributes(tag) {
                    if attr.name.starts_with("w:rsid")
                        || matches!(attr.name, "w14:paraId" | "w14:textId")
                    {
                        patches.delete(ByteSpan {
                            start: ev_start + attr.ws_start,
                            end: ev_start + attr.attr_end,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    patches.apply(&stripped).map_err(ReviewError::from)
}

fn extract_revision_authors(para_xml: &str) -> Result<Vec<String>, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut authors = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let name = e.name();
                let qn = name.as_ref();
                if is_revision_id_element(qn)
                    || matches!(qn, "w:moveFromRangeStart" | "w:moveToRangeStart")
                {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:author" {
                            let val = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map_err(|err| ReviewError::Xml(err.to_string()))?
                                .into_owned();
                            let trimmed = val.trim().to_string();
                            if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
                                authors.push(trimmed);
                            }
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(authors)
}

fn collect_comment_ids_in_xml(para_xml: &str) -> Result<Vec<String>, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut ids = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let name = e.name();
                let qn = name.as_ref();
                if matches!(qn, "w:commentRangeStart" | "w:commentReference") {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:id" {
                            let val = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map_err(|err| ReviewError::Xml(err.to_string()))?
                                .into_owned();
                            if !val.is_empty() && seen.insert(val.clone()) {
                                ids.push(val);
                            }
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(ids)
}

fn prepare_spliced_paragraph(
    from_p_xml: &str,
    into_para_id_raw: Option<&str>,
    into_para_id_upper: Option<&str>,
    used_doc_para_ids: &mut HashSet<String>,
    next_rev_id: &mut u64,
) -> Result<String, ReviewError> {
    let (stripped, _) = strip_comments_from_document_xml(from_p_xml)?;
    let mut reader = Reader::from_str(&stripped);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut range_rev_map: HashMap<(bool, String), String> = HashMap::new();
    let mut first_p = true;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let name = e.name();
                let qn = name.as_ref();
                let tag = &stripped[ev_start..ev_end];

                if first_p && qn == "w:p" {
                    first_p = false;
                    for attr in scan_tag_attributes(tag) {
                        if attr.name == "w14:paraId" {
                            let val_span = ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            };
                            let raw_val = &tag[attr.val_start..attr.val_end];
                            let upper = raw_val.trim().to_ascii_uppercase();
                            let differs_from_into =
                                into_para_id_upper.is_some_and(|ip| ip != upper);
                            if differs_from_into && used_doc_para_ids.contains(&upper) {
                                if let Some(ip_raw) = into_para_id_raw {
                                    patches.replace(val_span, escape_xml_attr(ip_raw));
                                }
                            } else if !upper.is_empty() {
                                used_doc_para_ids.insert(upper);
                            }
                        }
                    }
                    continue;
                }

                let is_move_from_range =
                    matches!(qn, "w:moveFromRangeStart" | "w:moveFromRangeEnd");
                let is_move_to_range = matches!(qn, "w:moveToRangeStart" | "w:moveToRangeEnd");

                if is_move_from_range || is_move_to_range || is_revision_id_element(qn) {
                    for attr in scan_tag_attributes(tag) {
                        if attr.name == "w:id" {
                            let val_span = ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            };
                            let raw_val = &tag[attr.val_start..attr.val_end];
                            let assigned = if is_move_from_range || is_move_to_range {
                                let key = (is_move_to_range, raw_val.to_string());
                                if let Some(existing) = range_rev_map.get(&key) {
                                    existing.clone()
                                } else {
                                    *next_rev_id += 1;
                                    let val = next_rev_id.to_string();
                                    range_rev_map.insert(key, val.clone());
                                    val
                                }
                            } else {
                                *next_rev_id += 1;
                                next_rev_id.to_string()
                            };
                            patches.replace(val_span, assigned);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    patches.apply(&stripped).map_err(ReviewError::from)
}

struct PendingImportComment {
    new_id: u64,
    author: String,
    date: String,
    initials: String,
    text: String,
    resolved: bool,
    parent_cid: Option<String>,
    new_para_id: String,
    new_durable_id: String,
}

fn import_non_duplicate_comments<B, R2>(
    into_pkg: &mut B,
    from_pkg: &R2,
    into_doc_xml: &mut String,
    from_doc_xml: &str,
    from_idx: &DocumentIndex,
    from_to_into_para: &HashMap<usize, usize>,
    reanchor_into_comments: &BTreeMap<usize, Vec<String>>,
) -> Result<(bool, usize, usize), ReviewError>
where
    B: MergePackageWrite,
    R2: MergePackageRead,
{
    let mut doc_changed = false;

    // First re-anchor any `into` comment IDs that existed on paragraphs replaced in Phase 1.
    if !reanchor_into_comments.is_empty() {
        let cur_idx = DocumentIndex::parse(into_doc_xml)?;
        let present_starts = collect_comment_ids_in_xml(into_doc_xml)?
            .into_iter()
            .collect::<HashSet<_>>();
        let mut missing_by_para: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for (p_idx, cids) in reanchor_into_comments {
            let missing: Vec<String> = cids
                .iter()
                .filter(|cid| !present_starts.contains(cid.as_str()))
                .cloned()
                .collect();
            if !missing.is_empty() {
                missing_by_para.insert(*p_idx, missing);
            }
        }
        if !missing_by_para.is_empty() {
            *into_doc_xml =
                anchor_comment_ids_on_paragraphs(into_doc_xml, &cur_idx, &missing_by_para)?;
            doc_changed = true;
        }
    }

    if !from_pkg.has_part("word/comments.xml") {
        return Ok((doc_changed, 0, 0));
    }

    let from_comments_xml = from_pkg.read_part_string("word/comments.xml")?;
    let from_ext_xml = if from_pkg.has_part("word/commentsExtended.xml") {
        Some(from_pkg.read_part_string("word/commentsExtended.xml")?)
    } else {
        None
    };
    let from_comments =
        parse_comments_full(&from_comments_xml, from_doc_xml, from_ext_xml.as_deref())?;
    if from_comments.is_empty() {
        return Ok((doc_changed, 0, 0));
    }

    let mut from_ref_para: HashMap<String, usize> = HashMap::new();
    for cr in &from_idx.comment_refs {
        if let Some(p_idx) = cr.para_idx {
            from_ref_para.entry(cr.id.clone()).or_insert(p_idx);
        }
    }

    let into_comments_xml = if into_pkg.has_part("word/comments.xml") {
        Some(into_pkg.read_part_string("word/comments.xml")?)
    } else {
        None
    };
    let into_ext_xml = if into_pkg.has_part("word/commentsExtended.xml") {
        Some(into_pkg.read_part_string("word/commentsExtended.xml")?)
    } else {
        None
    };
    let into_ids_xml = if into_pkg.has_part("word/commentsIds.xml") {
        Some(into_pkg.read_part_string("word/commentsIds.xml")?)
    } else {
        None
    };

    let into_comments = match into_comments_xml.as_deref() {
        Some(xml) => parse_comments(xml)?,
        None => Vec::new(),
    };
    let into_idx = DocumentIndex::parse(into_doc_xml)?;

    let mut existing_keys: HashMap<(String, String, String), Option<String>> = HashMap::new();
    for c in &into_comments {
        existing_keys.insert(
            (c.author.clone(), c.date.clone(), c.text.clone()),
            c.para_id.clone(),
        );
    }

    let mut next_comment_id = into_comments
        .iter()
        .filter_map(|c| c.id.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        .max(
            into_idx
                .comment_refs
                .iter()
                .filter_map(|c| c.id.parse::<u64>().ok())
                .max()
                .unwrap_or(0),
        )
        + 1;

    let mut used_hex: HashSet<String> = into_comments
        .iter()
        .filter_map(|c| norm_para_id(c.para_id.as_deref()))
        .collect();
    for p in &into_idx.paragraphs {
        if let Some(pid) = norm_para_id(p.para_id.as_deref()) {
            used_hex.insert(pid);
        }
    }
    if let Some(ref xml) = into_comments_xml {
        collect_hex_ids(xml, &mut used_hex);
    }
    if let Some(ref xml) = into_ext_xml {
        collect_hex_ids(xml, &mut used_hex);
    }
    if let Some(ref xml) = into_ids_xml {
        collect_hex_ids(xml, &mut used_hex);
    }

    let mut skipped_duplicate = 0usize;
    let mut pending: Vec<PendingImportComment> = Vec::new();
    let mut from_cid_to_new_para_id: HashMap<String, String> = HashMap::new();
    let mut anchors_by_para: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    for c in &from_comments {
        let Some(from_para_idx) = c.para_idx.or_else(|| from_ref_para.get(&c.id).copied()) else {
            continue;
        };
        let Some(&into_para_idx) = from_to_into_para.get(&from_para_idx) else {
            continue;
        };

        let key = (c.author.clone(), c.date.clone(), c.text.clone());
        if let Some(existing_pid) = existing_keys.get(&key) {
            skipped_duplicate += 1;
            if let Some(ep) = existing_pid {
                from_cid_to_new_para_id.insert(c.id.clone(), ep.clone());
            }
            continue;
        }

        let new_id = next_comment_id;
        next_comment_id += 1;
        let new_para_id = alloc_unique_hex_id(&mut used_hex, new_id ^ 0x1A2B_3C4D);
        let new_durable_id = alloc_unique_hex_id(&mut used_hex, new_id ^ 0x5E6F_7081);

        existing_keys.insert(key, Some(new_para_id.clone()));
        from_cid_to_new_para_id.insert(c.id.clone(), new_para_id.clone());
        anchors_by_para
            .entry(into_para_idx)
            .or_default()
            .push(new_id.to_string());

        let initials = if c.initials.trim().is_empty() {
            derive_initials(&c.author)
        } else {
            c.initials.clone()
        };

        pending.push(PendingImportComment {
            new_id,
            author: c.author.clone(),
            date: c.date.clone(),
            initials,
            text: c.text.clone(),
            resolved: c.resolved,
            parent_cid: c.parent_id.clone(),
            new_para_id,
            new_durable_id,
        });
    }

    if pending.is_empty() {
        return Ok((doc_changed, 0, skipped_duplicate));
    }

    *into_doc_xml = anchor_comment_ids_on_paragraphs(into_doc_xml, &into_idx, &anchors_by_para)?;
    doc_changed = true;

    let mut comment_els = String::new();
    let mut ext_els = String::new();
    let mut ids_els = String::new();

    for pc in &pending {
        let runs = build_comment_runs_xml(&pc.text);
        comment_els.push_str(&format!(
            r#"<w:comment w:id="{}" w:author="{}" w:date="{}" w:initials="{}"><w:p w14:paraId="{}">{runs}</w:p></w:comment>"#,
            pc.new_id,
            escape_xml_attr(&pc.author),
            escape_xml_attr(&pc.date),
            escape_xml_attr(&pc.initials),
            pc.new_para_id
        ));

        let parent_attr = pc
            .parent_cid
            .as_deref()
            .and_then(|cid| from_cid_to_new_para_id.get(cid))
            .map(|pid| format!(r#" w15:paraIdParent="{}""#, escape_xml_attr(pid)))
            .unwrap_or_default();
        let done_val = if pc.resolved { "1" } else { "0" };
        ext_els.push_str(&format!(
            r#"<w15:commentEx w15:paraId="{}"{parent_attr} w15:done="{done_val}"/>"#,
            pc.new_para_id
        ));
        ids_els.push_str(&format!(
            r#"<w16cid:commentId w16cid:paraId="{}" w16cid:durableId="{}"/>"#,
            pc.new_para_id, pc.new_durable_id
        ));
    }

    let updated_comments_xml = if let Some(existing) = into_comments_xml.as_deref() {
        let patched_root = ensure_w14_ns_on_comments(existing);
        insert_before_closing_or_expand(
            &patched_root,
            "</w:comments>",
            "<w:comments",
            &comment_els,
            "word/comments.xml",
        )?
    } else {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">{comment_els}</w:comments>"#
        )
    };
    verify_well_formed_xml(&updated_comments_xml)?;
    into_pkg.set_part_string("word/comments.xml", &updated_comments_xml);

    let updated_ext_xml = if let Some(existing) = into_ext_xml.as_deref() {
        insert_before_closing_or_expand(
            existing,
            "</w15:commentsEx>",
            "<w15:commentsEx",
            &ext_els,
            "word/commentsExtended.xml",
        )?
    } else {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w15">{ext_els}</w15:commentsEx>"#
        )
    };
    verify_well_formed_xml(&updated_ext_xml)?;
    into_pkg.set_part_string("word/commentsExtended.xml", &updated_ext_xml);

    let updated_ids_xml = if let Some(existing) = into_ids_xml.as_deref() {
        insert_before_closing_or_expand(
            existing,
            "</w16cid:commentsIds>",
            "<w16cid:commentsIds",
            &ids_els,
            "word/commentsIds.xml",
        )?
    } else {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w16cid:commentsIds xmlns:w16cid="http://schemas.microsoft.com/office/word/2016/wordml/cid" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w16cid">{ids_els}</w16cid:commentsIds>"#
        )
    };
    verify_well_formed_xml(&updated_ids_xml)?;
    into_pkg.set_part_string("word/commentsIds.xml", &updated_ids_xml);

    if into_pkg.has_part("[Content_Types].xml") {
        let ct = into_pkg.read_part_string("[Content_Types].xml")?;
        let (ct2, changed) = ensure_comments_in_content_types(&ct)?;
        if changed {
            verify_well_formed_xml(&ct2)?;
            into_pkg.set_part_string("[Content_Types].xml", &ct2);
        }
    }

    let rels_base = if into_pkg.has_part("word/_rels/document.xml.rels") {
        into_pkg.read_part_string("word/_rels/document.xml.rels")?
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };
    let (rels2, rels_changed) = ensure_comments_in_rels(&rels_base)?;
    if rels_changed || !into_pkg.has_part("word/_rels/document.xml.rels") {
        verify_well_formed_xml(&rels2)?;
        into_pkg.set_part_string("word/_rels/document.xml.rels", &rels2);
    }

    Ok((doc_changed, pending.len(), skipped_duplicate))
}

fn build_comment_runs_xml(text: &str) -> String {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    if lines.len() <= 1 {
        let line = lines.first().copied().unwrap_or("");
        return format!(
            r#"<w:r><w:t{}>{}</w:t></w:r>"#,
            space_preserve_attr(line),
            escape_xml_text(line)
        );
    }
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push_str("<w:r><w:br/></w:r>");
        }
        out.push_str(&format!(
            r#"<w:r><w:t{}>{}</w:t></w:r>"#,
            space_preserve_attr(line),
            escape_xml_text(line)
        ));
    }
    out
}

fn anchor_comment_ids_on_paragraphs(
    doc_xml: &str,
    idx: &DocumentIndex,
    anchors_by_para: &BTreeMap<usize, Vec<String>>,
) -> Result<String, ReviewError> {
    let mut patches = PatchSet::new();

    for (&para_idx, cids) in anchors_by_para {
        let para = idx.paragraphs.get(para_idx).ok_or_else(|| {
            ReviewError::Edit(format!(
                "comment target paragraph p{para_idx} out of bounds (len={})",
                idx.paragraphs.len()
            ))
        })?;
        let mut starts = String::new();
        let mut ends = String::new();
        for cid in cids {
            starts.push_str(&format!(r#"<w:commentRangeStart w:id="{cid}"/>"#));
            ends.push_str(&format!(
                r#"<w:commentRangeEnd w:id="{cid}"/><w:r><w:commentReference w:id="{cid}"/></w:r>"#
            ));
        }

        let p_xml = para.span.slice(doc_xml);
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            let start_offset = para
                .p_pr_end
                .unwrap_or_else(|| para.span.start + p_xml.find('>').map(|i| i + 1).unwrap_or(0));
            let end_offset = para.span.start + rel_close;
            if start_offset == end_offset {
                patches.insert_at(start_offset, format!("{starts}{ends}"));
            } else {
                patches.insert_at(start_offset, starts);
                patches.insert_at(end_offset, ends);
            }
        } else {
            let open_prefix = p_xml.trim_end().trim_end_matches("/>");
            patches.replace(para.span, format!("{open_prefix}>{starts}{ends}</w:p>"));
        }
    }

    patches.apply(doc_xml).map_err(ReviewError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comments::parse_comments_with_anchors;
    use std::collections::BTreeMap;

    #[derive(Clone, Default)]
    struct MemPkg {
        parts: BTreeMap<String, Vec<u8>>,
    }

    impl MemPkg {
        fn with_xml(parts: &[(&str, &str)]) -> Self {
            let mut m = Self::default();
            for (k, v) in parts {
                m.parts.insert((*k).to_string(), v.as_bytes().to_vec());
            }
            m
        }
    }

    impl MergePackageRead for MemPkg {
        fn has_part(&self, name: &str) -> bool {
            self.parts.contains_key(name)
        }
        fn part_names(&self) -> Vec<String> {
            self.parts.keys().cloned().collect()
        }
        fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
            let bytes = self
                .parts
                .get(name)
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))?;
            String::from_utf8(bytes.clone()).map_err(|e| ReviewError::Edit(e.to_string()))
        }
        fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
            self.parts
                .get(name)
                .cloned()
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))
        }
    }

    impl MergePackageWrite for MemPkg {
        fn set_part_string(&mut self, name: &str, content: &str) {
            self.parts
                .insert(name.to_string(), content.as_bytes().to_vec());
        }
        fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
            self.parts.insert(name.to_string(), data);
        }
    }

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>{body}</w:body></w:document>"#
        )
    }

    const CT_MIN: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    const RELS_MIN: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

    #[test]
    fn merges_non_conflicting_revisions_and_comments_and_reports_conflict() {
        let base_doc = wrap_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>First intro sentence.</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:r><w:t>Second methods sentence.</w:t></w:r></w:p>"#,
        ));
        // Co-author A edited p0 with Track Changes (rev id=1) and has an existing comment id=1 on p0.
        let into_doc = wrap_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:commentRangeStart w:id="1"/><w:r><w:t xml:space="preserve">First </w:t></w:r><w:del w:id="1" w:author="AuthorA" w:date="2026-12-01T00:00:00Z"><w:r><w:delText>intro</w:delText></w:r></w:del><w:ins w:id="2" w:author="AuthorA" w:date="2026-12-01T00:00:00Z"><w:r><w:t>revised intro</w:t></w:r></w:ins><w:r><w:t xml:space="preserve"> sentence.</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:r><w:t>Second methods sentence.</w:t></w:r></w:p>"#,
        ));
        let into_comments = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:comment w:id="1" w:author="SharedReviewer" w:date="2026-12-01T00:00:00Z" w:initials="SR"><w:p w14:paraId="11111111"><w:r><w:t>Duplicate baseline note</w:t></w:r></w:p></w:comment></w:comments>"#;

        // Co-author B also edited conflicting p0 (rev id=1), edited non-conflicting p1 (rev id=2) + added comment on p1, plus kept duplicate baseline comment on p0.
        let from_doc = wrap_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:commentRangeStart w:id="1"/><w:r><w:t xml:space="preserve">First </w:t></w:r><w:del w:id="1" w:author="AuthorB" w:date="2026-12-01T01:00:00Z"><w:r><w:delText>intro</w:delText></w:r></w:del><w:ins w:id="2" w:author="AuthorB" w:date="2026-12-01T01:00:00Z"><w:r><w:t>alternate intro</w:t></w:r></w:ins><w:r><w:t xml:space="preserve"> sentence.</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:commentRangeStart w:id="2"/><w:r><w:t xml:space="preserve">Second </w:t></w:r><w:ins w:id="3" w:author="AuthorB" w:date="2026-12-01T01:00:00Z"><w:r><w:t>updated </w:t></w:r></w:ins><w:r><w:t>methods sentence.</w:t></w:r><w:commentRangeEnd w:id="2"/><w:r><w:commentReference w:id="2"/></w:r></w:p>"#,
        ));
        let from_comments = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:comment w:id="1" w:author="SharedReviewer" w:date="2026-12-01T00:00:00Z" w:initials="SR"><w:p w14:paraId="11111111"><w:r><w:t>Duplicate baseline note</w:t></w:r></w:p></w:comment><w:comment w:id="2" w:author="AuthorB" w:date="2026-12-01T01:05:00Z" w:initials="AB"><w:p w14:paraId="22222222"><w:r><w:t>Check equation units here.</w:t></w:r></w:p></w:comment></w:comments>"#;

        let base_pkg = MemPkg::with_xml(&[("word/document.xml", &base_doc)]);
        let mut into_pkg = MemPkg::with_xml(&[
            ("word/document.xml", &into_doc),
            ("word/comments.xml", into_comments),
            ("[Content_Types].xml", CT_MIN),
            ("word/_rels/document.xml.rels", RELS_MIN),
        ]);
        let from_pkg = MemPkg::with_xml(&[
            ("word/document.xml", &from_doc),
            ("word/comments.xml", from_comments),
        ]);

        let rep = merge_coauthor_feedback(
            &base_pkg,
            &mut into_pkg,
            &from_pkg,
            &MergeFeedbackOptions {
                comments_only: false,
            },
        )
        .unwrap();

        assert_eq!(rep.merged_paragraphs, 1);
        assert_eq!(rep.conflicts.len(), 1);
        assert_eq!(rep.conflicts[0].para_idx, 0);
        assert_eq!(rep.conflicts[0].para_id.as_deref(), Some("00000001"));
        assert_eq!(rep.conflicts[0].into_text, "First revised intro sentence.");
        assert_eq!(
            rep.conflicts[0].from_text,
            "First alternate intro sentence."
        );
        assert_eq!(rep.conflicts[0].from_authors, vec!["AuthorB".to_string()]);
        assert_eq!(rep.comments_imported, 1);
        assert_eq!(rep.comments_skipped_duplicate, 1);

        let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
        let merged_idx = DocumentIndex::parse(&merged_doc).unwrap();
        assert!(merged_idx.ignorable_ok);
        // p0 kept Co-author A's edit untouched; p1 imported Co-author B's Track Changes cleanly.
        assert_eq!(
            merged_idx.paragraphs[0].final_text,
            "First revised intro sentence."
        );
        assert_eq!(
            merged_idx.paragraphs[1].final_text,
            "Second updated methods sentence."
        );
        // Revision ID on imported p1 (<w:ins w:id="3">) must not collide with p0's IDs 1, 2.
        assert!(merged_idx.revision_stats.duplicate_rev_ids.is_empty());
        assert_eq!(merged_idx.revision_stats.max_id, 3);

        // Comment parts & registrations must be present and well-formed without ID collisions.
        let cxml = into_pkg.read_part_string("word/comments.xml").unwrap();
        let parsed = parse_comments_with_anchors(&cxml, &merged_doc).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].id, "2");
        assert_eq!(parsed[1].para_idx, Some(1));
        assert_eq!(parsed[1].text, "Check equation units here.");
        assert!(into_pkg.has_part("word/commentsExtended.xml"));
        assert!(into_pkg.has_part("word/commentsIds.xml"));
        let ct = into_pkg.read_part_string("[Content_Types].xml").unwrap();
        assert!(ct.contains("/word/comments.xml"));
        assert!(ct.contains("/word/commentsExtended.xml"));
        assert!(ct.contains("/word/commentsIds.xml"));
        let rels = into_pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        assert!(rels.contains("comments.xml"));
        assert!(rels.contains("commentsExtended.xml"));
        assert!(rels.contains("commentsIds.xml"));
    }

    #[test]
    fn comments_only_imports_comments_without_splicing_paragraphs() {
        let base_doc = wrap_doc(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Original body text.</w:t></w:r></w:p>"#,
        );
        let into_doc = wrap_doc(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Original body text.</w:t></w:r></w:p>"#,
        );
        let from_doc = wrap_doc(
            r#"<w:p w14:paraId="00000001"><w:commentRangeStart w:id="1"/><w:ins w:id="1" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Added </w:t></w:r></w:ins><w:r><w:t>Original body text.</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
        );
        let from_comments = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:comment w:id="1" w:author="AuthorB" w:date="2026-12-01T02:00:00Z" w:initials="AB"><w:p w14:paraId="33333333"><w:r><w:t>Please verify citation.</w:t></w:r></w:p></w:comment></w:comments>"#;

        let base_pkg = MemPkg::with_xml(&[("word/document.xml", &base_doc)]);
        let mut into_pkg = MemPkg::with_xml(&[
            ("word/document.xml", &into_doc),
            ("[Content_Types].xml", CT_MIN),
            ("word/_rels/document.xml.rels", RELS_MIN),
        ]);
        let from_pkg = MemPkg::with_xml(&[
            ("word/document.xml", &from_doc),
            ("word/comments.xml", from_comments),
        ]);

        let rep = merge_coauthor_feedback(
            &base_pkg,
            &mut into_pkg,
            &from_pkg,
            &MergeFeedbackOptions {
                comments_only: true,
            },
        )
        .unwrap();

        assert_eq!(rep.merged_paragraphs, 0);
        assert!(rep.conflicts.is_empty());
        assert_eq!(rep.comments_imported, 1);

        let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
        let merged_idx = DocumentIndex::parse(&merged_doc).unwrap();
        assert_eq!(merged_idx.paragraphs[0].final_text, "Original body text.");
        assert!(!merged_idx.paragraphs[0].has_revisions);

        let cxml = into_pkg.read_part_string("word/comments.xml").unwrap();
        let parsed = parse_comments_with_anchors(&cxml, &merged_doc).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].para_idx, Some(0));
        assert_eq!(parsed[0].text, "Please verify citation.");
    }

    #[test]
    fn fingerprint_fallback_aligns_when_paraid_differs_and_preserves_omath() {
        let base_doc = wrap_doc(
            r#"<w:p w14:paraId="AAAA0001"><w:r><w:t>Energy balance holds.</w:t></w:r><m:oMath><m:r><m:t>Q=0</m:t></m:r></m:oMath></w:p>"#,
        );
        let into_doc = wrap_doc(
            r#"<w:p w14:paraId="AAAA0001"><w:r><w:t>Energy balance holds.</w:t></w:r><m:oMath><m:r><m:t>Q=0</m:t></m:r></m:oMath></w:p>"#,
        );
        // Different w14:paraId, but original_text matches base's final_text and keeps <m:oMath> outside <w:ins>.
        let from_doc = wrap_doc(
            r#"<w:p w14:paraId="BBBB0001"><w:r><w:t xml:space="preserve">Energy balance </w:t></w:r><w:ins w:id="5" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>strictly </w:t></w:r></w:ins><w:r><w:t>holds.</w:t></w:r><m:oMath><m:r><m:t>Q=0</m:t></m:r></m:oMath></w:p>"#,
        );

        let base_pkg = MemPkg::with_xml(&[("word/document.xml", &base_doc)]);
        let mut into_pkg = MemPkg::with_xml(&[("word/document.xml", &into_doc)]);
        let from_pkg = MemPkg::with_xml(&[("word/document.xml", &from_doc)]);

        let rep = merge_coauthor_feedback(
            &base_pkg,
            &mut into_pkg,
            &from_pkg,
            &MergeFeedbackOptions::default(),
        )
        .unwrap();

        assert_eq!(rep.merged_paragraphs, 1);
        assert!(rep.conflicts.is_empty());

        let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&merged_doc).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            "Energy balance strictly holds."
        );
        assert_eq!(idx.math_spans.len(), 1);
        assert!(!idx.math_spans[0].wrapped_in_revision);
    }

    #[test]
    fn crlf_comment_runs_strip_carriage_returns_from_wt() {
        let single = build_comment_runs_xml("Single line\r");
        assert!(!single.contains('\r'));
        assert!(single.contains("<w:t>Single line</w:t>"));

        let multi = build_comment_runs_xml("Line A\r\nLine B\r");
        assert!(!multi.contains('\r'));
        assert!(multi.contains("<w:t>Line A</w:t></w:r><w:r><w:br/></w:r><w:r><w:t>Line B</w:t>"));
    }
}
