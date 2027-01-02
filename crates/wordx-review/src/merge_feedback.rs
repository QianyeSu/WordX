use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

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
    ensure_comments_in_rels, ensure_w14_ns_on_comments, find_open_tag_end,
    insert_before_closing_or_expand, parse_comments_full, sync_root_xmlns_and_ignorable,
};
use crate::figure::{ensure_image_content_type, next_doc_pr_id, next_media_paths};
use crate::merge::{
    MergePackageRead, MergePackageWrite, RelRecord, is_revision_id_element, parse_rels,
};
use crate::sanitize::{resolve_rel_target, scan_tag_attributes};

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
    let mut into_by_pid: HashMap<(bool, String), usize> = HashMap::new();
    for p in &into_idx.paragraphs {
        if !used_into.contains(&p.index)
            && let Some(pid) = norm_para_id(p.para_id.as_deref())
        {
            into_by_pid.entry((p.in_textbox, pid)).or_insert(p.index);
        }
    }
    for p in &from_idx.paragraphs {
        if let std::collections::hash_map::Entry::Vacant(e) = from_to_into_para.entry(p.index)
            && let Some(pid) = norm_para_id(p.para_id.as_deref())
            && let Some(i_idx) = into_by_pid.remove(&(p.in_textbox, pid))
        {
            e.insert(i_idx);
        }
    }

    let mut report = MergeFeedbackReport::default();
    let mut doc_changed = false;
    let mut into_comment_markers = scan_comment_marker_locations(&into_doc_xml)?;
    let mut reanchor_cids: HashSet<String> = HashSet::new();

    if !opts.comments_only {
        let mut splice_ctx = build_splice_context(into_pkg, from_pkg, &into_doc_xml, &into_idx)?;
        let into_containment = TextboxContainmentIndex::build(&into_idx.paragraphs);
        let mut doc_patches = PatchSet::new();
        let mut applied_ops: Vec<(ByteSpan, usize)> = Vec::new();
        let mut scheduled_outer_indices: HashSet<usize> = HashSet::new();
        let mut replaced_outer_pairs: Vec<(usize, usize)> = Vec::new();

        let mut pair_states: Vec<Option<(usize, usize, bool, bool)>> =
            vec![None; base_idx.paragraphs.len()];
        let mut into_para_modified = vec![false; into_idx.paragraphs.len()];
        for (b_i, base_p) in base_idx.paragraphs.iter().enumerate() {
            let (Some(i_i), Some(f_i)) = (base_to_into[b_i], base_to_from[b_i]) else {
                continue;
            };
            let into_p = &into_idx.paragraphs[i_i];
            let from_p = &from_idx.paragraphs[f_i];
            let into_changed = para_changed(&base_doc_xml, base_p, &into_doc_xml, into_p)?;
            let from_changed = para_changed(&base_doc_xml, base_p, &from_doc_xml, from_p)?;
            if into_changed {
                into_para_modified[i_i] = true;
            }
            pair_states[b_i] = Some((i_i, f_i, into_changed, from_changed));
        }

        let mut splice_targets: Vec<(usize, usize)> = Vec::new();
        for (b_i, base_p) in base_idx.paragraphs.iter().enumerate() {
            let Some((i_i, f_i, into_changed, from_changed)) = pair_states[b_i] else {
                continue;
            };
            if !from_changed {
                continue;
            }
            let into_p = &into_idx.paragraphs[i_i];
            let from_p = &from_idx.paragraphs[f_i];

            if into_p.in_textbox
                && into_containment
                    .enclosing_outers(into_p.index)
                    .iter()
                    .any(|outer_idx| scheduled_outer_indices.contains(outer_idx))
            {
                continue;
            }

            let descendant_into_changed = !into_p.in_textbox
                && into_containment
                    .inners(into_p.index)
                    .iter()
                    .any(|&child_idx| into_para_modified[child_idx]);

            if into_changed || descendant_into_changed {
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
                for cid in collect_comment_ids_in_xml(into_p_xml)? {
                    reanchor_cids.insert(cid);
                }
                if !into_p.in_textbox {
                    scheduled_outer_indices.insert(into_p.index);
                    replaced_outer_pairs.push((into_p.index, from_p.index));
                }
                splice_targets.push((i_i, f_i));
            }
        }

        preallocate_spliced_bookmark_names(
            &from_doc_xml,
            &from_idx,
            &splice_targets,
            &mut splice_ctx,
        )?;

        for (i_i, f_i) in splice_targets {
            let into_p = &into_idx.paragraphs[i_i];
            let from_p = &from_idx.paragraphs[f_i];
            let from_p_xml = from_p.span.slice(&from_doc_xml);
            let into_pid_upper = norm_para_id(into_p.para_id.as_deref());
            let prepared = prepare_spliced_paragraph(
                from_p_xml,
                into_p.para_id.as_deref(),
                into_pid_upper.as_deref(),
                into_pkg,
                from_pkg,
                &mut splice_ctx,
            )?;
            applied_ops.push((into_p.span, prepared.len()));
            doc_patches.replace(into_p.span, prepared);
            report.merged_paragraphs += 1;
        }

        if report.merged_paragraphs > 0 {
            into_doc_xml = doc_patches.apply(&into_doc_xml)?;
            let pre_sync_len = into_doc_xml.len();
            into_doc_xml = sync_root_xmlns_and_ignorable(&into_doc_xml, &from_doc_xml)?;
            let root_shift = into_doc_xml.len() as isize - pre_sync_len as isize;
            verify_well_formed_xml(&into_doc_xml)?;
            doc_changed = true;
            commit_splice_rels_and_content_types(into_pkg, &splice_ctx)?;

            let post_idx = DocumentIndex::parse(&into_doc_xml)?;
            let mut orig_to_post = map_pre_to_post_para_indices(
                &into_idx.paragraphs,
                &post_idx.paragraphs,
                &applied_ops,
                root_shift,
            );
            remap_replaced_outer_textboxes(
                &replaced_outer_pairs,
                &into_idx.paragraphs,
                &from_idx.paragraphs,
                &post_idx.paragraphs,
                &into_containment,
                &mut orig_to_post,
                &mut from_to_into_para,
            );
            for (_, v) in &mut from_to_into_para {
                if let Some(&mapped) = orig_to_post.get(v) {
                    *v = mapped;
                }
            }
            for loc in into_comment_markers.values_mut() {
                loc.start_para = loc.start_para.and_then(|p| orig_to_post.get(&p).copied());
                loc.end_para = loc.end_para.and_then(|p| orig_to_post.get(&p).copied());
                loc.ref_para = loc.ref_para.and_then(|p| orig_to_post.get(&p).copied());
            }
        }
    }

    let (into_doc_after_comments, imported, skipped) = import_non_duplicate_comments(
        into_pkg,
        from_pkg,
        &mut into_doc_xml,
        &from_doc_xml,
        &from_idx,
        &from_to_into_para,
        &into_comment_markers,
        &reanchor_cids,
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

#[derive(Debug, Default)]
struct TextboxContainmentIndex {
    has_textboxes: bool,
    outer_to_inners: HashMap<usize, Vec<usize>>,
    inner_to_outers: HashMap<usize, Vec<usize>>,
}

impl TextboxContainmentIndex {
    fn build(paragraphs: &[ParagraphSpan]) -> Self {
        let mut index = Self::default();
        let mut open_outers: Vec<(usize, ByteSpan)> = Vec::new();
        for p in paragraphs {
            while let Some(&(_, outer_span)) = open_outers.last() {
                if p.span.start >= outer_span.end {
                    open_outers.pop();
                } else {
                    break;
                }
            }
            if !p.in_textbox {
                open_outers.push((p.index, p.span));
            } else {
                index.has_textboxes = true;
                for &(outer_idx, outer_span) in &open_outers {
                    if p.span.start >= outer_span.start && p.span.end <= outer_span.end {
                        index
                            .outer_to_inners
                            .entry(outer_idx)
                            .or_default()
                            .push(p.index);
                        index
                            .inner_to_outers
                            .entry(p.index)
                            .or_default()
                            .push(outer_idx);
                    }
                }
            }
        }
        index
    }

    fn has_textboxes(&self) -> bool {
        self.has_textboxes
    }

    fn inners(&self, outer_idx: usize) -> &[usize] {
        self.outer_to_inners
            .get(&outer_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn enclosing_outers(&self, inner_idx: usize) -> &[usize] {
        self.inner_to_outers
            .get(&inner_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

fn remap_replaced_outer_textboxes(
    replaced_outer_pairs: &[(usize, usize)],
    into_paragraphs: &[ParagraphSpan],
    from_paragraphs: &[ParagraphSpan],
    post_paragraphs: &[ParagraphSpan],
    into_containment: &TextboxContainmentIndex,
    orig_to_post: &mut HashMap<usize, usize>,
    from_to_into_para: &mut HashMap<usize, usize>,
) {
    if replaced_outer_pairs.is_empty() {
        return;
    }
    let from_containment = TextboxContainmentIndex::build(from_paragraphs);
    let post_containment = TextboxContainmentIndex::build(post_paragraphs);
    if !into_containment.has_textboxes()
        && !from_containment.has_textboxes()
        && !post_containment.has_textboxes()
    {
        return;
    }
    for &(orig_outer_i, f_outer_i) in replaced_outer_pairs {
        let Some(&post_outer_i) = orig_to_post.get(&orig_outer_i) else {
            continue;
        };
        let orig_inners = into_containment.inners(orig_outer_i);
        let f_inners = from_containment.inners(f_outer_i);
        let p_inners = post_containment.inners(post_outer_i);
        if !orig_inners.is_empty() {
            let mut p_inners_by_pid: HashMap<String, usize> =
                HashMap::with_capacity(p_inners.len());
            for &p_in_idx in p_inners {
                if let Some(pid) = norm_para_id(post_paragraphs[p_in_idx].para_id.as_deref()) {
                    p_inners_by_pid.entry(pid).or_insert(p_in_idx);
                }
            }
            for (pos, &orig_in_idx) in orig_inners.iter().enumerate() {
                let mapped = norm_para_id(into_paragraphs[orig_in_idx].para_id.as_deref())
                    .and_then(|pid| p_inners_by_pid.get(&pid).copied())
                    .or_else(|| {
                        (!p_inners.is_empty()).then(|| p_inners[pos.min(p_inners.len() - 1)])
                    })
                    .unwrap_or(post_outer_i);
                orig_to_post.insert(orig_in_idx, mapped);
            }
        }
        for (&f_in, &p_in) in f_inners.iter().zip(p_inners.iter()) {
            from_to_into_para.insert(f_in, p_in);
        }
    }
}

fn nearest_in_set(set: &BTreeSet<usize>, b_i: usize) -> Option<usize> {
    let pred = set.range(..=b_i).next_back().copied();
    let succ = set.range(b_i..).next().copied();
    match (pred, succ) {
        (Some(p), Some(s)) => {
            if (b_i.abs_diff(p), p) <= (b_i.abs_diff(s), s) {
                Some(p)
            } else {
                Some(s)
            }
        }
        (Some(p), None) => Some(p),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}

fn remove_from_fp_index(
    index: &mut HashMap<(bool, String), BTreeSet<usize>>,
    key: (bool, String),
    t_i: usize,
) {
    if let std::collections::hash_map::Entry::Occupied(mut entry) = index.entry(key) {
        entry.get_mut().remove(&t_i);
        if entry.get().is_empty() {
            entry.remove();
        }
    }
}

fn align_base_to_target(base: &[ParagraphSpan], target: &[ParagraphSpan]) -> Vec<Option<usize>> {
    let mut map: Vec<Option<usize>> = vec![None; base.len()];
    let mut used_target = vec![false; target.len()];
    let mut matched_count = 0usize;

    // Pass 1: primary alignment by w14:paraId (case-insensitive) within matching story scope.
    let mut target_by_pid: HashMap<(bool, String), VecDeque<usize>> =
        HashMap::with_capacity(target.len());
    for (t_i, tp) in target.iter().enumerate() {
        if let Some(t_pid) = norm_para_id(tp.para_id.as_deref()) {
            target_by_pid
                .entry((tp.in_textbox, t_pid))
                .or_default()
                .push_back(t_i);
        }
    }

    for (b_i, bp) in base.iter().enumerate() {
        let Some(b_pid) = norm_para_id(bp.para_id.as_deref()) else {
            continue;
        };
        if let Some(queue) = target_by_pid.get_mut(&(bp.in_textbox, b_pid))
            && let Some(t_i) = queue.pop_front()
        {
            map[b_i] = Some(t_i);
            used_target[t_i] = true;
            matched_count += 1;
        }
    }

    // Pass 2: fallback by normalized final/original text fingerprint when paraId differs or is absent.
    if matched_count < base.len() && matched_count < target.len() {
        let remaining = target.len() - matched_count;
        let mut by_final: HashMap<(bool, String), BTreeSet<usize>> =
            HashMap::with_capacity(remaining);
        let mut by_orig: HashMap<(bool, String), BTreeSet<usize>> =
            HashMap::with_capacity(remaining);
        let mut target_fps: Vec<Option<(String, String)>> = vec![None; target.len()];

        for (t_i, tp) in target.iter().enumerate() {
            if used_target[t_i] {
                continue;
            }
            let t_final = norm_text_fp(&tp.final_text);
            let t_orig = norm_text_fp(&tp.original_text);
            if !t_final.is_empty() {
                by_final
                    .entry((tp.in_textbox, t_final.clone()))
                    .or_default()
                    .insert(t_i);
            }
            if !t_orig.is_empty() {
                by_orig
                    .entry((tp.in_textbox, t_orig.clone()))
                    .or_default()
                    .insert(t_i);
            }
            target_fps[t_i] = Some((t_final, t_orig));
        }

        for (b_i, bp) in base.iter().enumerate() {
            if map[b_i].is_some() {
                continue;
            }
            let b_final = norm_text_fp(&bp.final_text);
            let b_orig = norm_text_fp(&bp.original_text);
            if b_final.is_empty() && b_orig.is_empty() {
                continue;
            }

            let key_final = (bp.in_textbox, b_final);
            let key_orig = (bp.in_textbox, b_orig);

            let matched_t_i = (!key_final.1.is_empty())
                .then(|| {
                    by_final
                        .get(&key_final)
                        .and_then(|s| nearest_in_set(s, b_i))
                })
                .flatten()
                .or_else(|| {
                    (!key_final.1.is_empty())
                        .then(|| by_orig.get(&key_final).and_then(|s| nearest_in_set(s, b_i)))
                        .flatten()
                })
                .or_else(|| {
                    (!key_orig.1.is_empty())
                        .then(|| by_final.get(&key_orig).and_then(|s| nearest_in_set(s, b_i)))
                        .flatten()
                })
                .or_else(|| {
                    (!key_orig.1.is_empty())
                        .then(|| by_orig.get(&key_orig).and_then(|s| nearest_in_set(s, b_i)))
                        .flatten()
                });

            if let Some(t_i) = matched_t_i {
                map[b_i] = Some(t_i);
                used_target[t_i] = true;
                if let Some((t_final, t_orig)) = target_fps[t_i].take() {
                    let in_tb = target[t_i].in_textbox;
                    if !t_final.is_empty() {
                        remove_from_fp_index(&mut by_final, (in_tb, t_final), t_i);
                    }
                    if !t_orig.is_empty() {
                        remove_from_fp_index(&mut by_orig, (in_tb, t_orig), t_i);
                    }
                }
            }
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
            && base[b_cursor].in_textbox == target[t_cursor].in_textbox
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
    if base_p.in_textbox
        && (base_p.final_text != cand_p.final_text
            || base_p.original_text != cand_p.original_text
            || base_p.has_revisions != cand_p.has_revisions)
    {
        return Ok(true);
    }
    let base_norm = normalized_para_signature(base_p.span.slice(base_doc_xml), base_p.in_textbox)?;
    let cand_norm = normalized_para_signature(cand_p.span.slice(cand_doc_xml), cand_p.in_textbox)?;
    Ok(base_norm != cand_norm)
}

fn normalized_para_signature(para_xml: &str, is_in_textbox: bool) -> Result<String, ReviewError> {
    let (stripped, _) = strip_comments_from_document_xml(para_xml)?;
    let mut reader = Reader::from_str(&stripped);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut txbx_content_start: Option<(usize, usize)> = None;
    let mut depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if !is_in_textbox && e.name().as_ref() == "w:txbxContent" {
                    if txbx_content_start.is_none() {
                        txbx_content_start = Some((ev_end, depth));
                    }
                    continue;
                }
                if txbx_content_start.is_some() {
                    continue;
                }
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
            Event::Empty(_) => {
                if txbx_content_start.is_some() {
                    continue;
                }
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
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                if let Some((inner_start, t_depth)) = txbx_content_start
                    && closing_depth == t_depth
                    && e.name().as_ref() == "w:txbxContent"
                {
                    txbx_content_start = None;
                    if inner_start < ev_start {
                        patches.delete(ByteSpan {
                            start: inner_start,
                            end: ev_start,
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
                if (is_revision_id_element(qn)
                    || matches!(qn, "w:moveFromRangeStart" | "w:moveToRangeStart"))
                    && let Some(val) = wordx_span::attr_value_lossy(e, "w:author")
                {
                    let trimmed = val.trim().to_string();
                    if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
                        authors.push(trimmed);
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
                if matches!(
                    qn,
                    "w:commentRangeStart" | "w:commentRangeEnd" | "w:commentReference"
                ) && let Some(val) = wordx_span::attr_value_lossy(e, "w:id")
                    && !val.is_empty()
                    && seen.insert(val.clone())
                {
                    ids.push(val);
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(ids)
}

#[derive(Debug, Default, Clone)]
struct CommentSpanInfo {
    start_para: Option<usize>,
    end_para: Option<usize>,
    ref_para: Option<usize>,
}

fn scan_comment_marker_locations(
    doc_xml: &str,
) -> Result<HashMap<String, CommentSpanInfo>, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut map: HashMap<String, CommentSpanInfo> = HashMap::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match tag {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:commentRangeStart" | "w:commentRangeEnd" | "w:commentReference"
                        if del_depth == 0 =>
                    {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                            && let Some(&p_idx) = para_stack.last()
                        {
                            let entry = map.entry(id).or_default();
                            match tag {
                                "w:commentRangeStart" => {
                                    entry.start_para.get_or_insert(p_idx);
                                }
                                "w:commentRangeEnd" => {
                                    entry.end_para = Some(p_idx);
                                }
                                _ => {
                                    entry.ref_para.get_or_insert(p_idx);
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
                let qn = e.name();
                let tag = qn.as_ref();
                match tag {
                    "w:p" => next_para_idx += 1,
                    "w:commentRangeStart" | "w:commentRangeEnd" | "w:commentReference"
                        if del_depth == 0 =>
                    {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                            && let Some(&p_idx) = para_stack.last()
                        {
                            let entry = map.entry(id).or_default();
                            match tag {
                                "w:commentRangeStart" => {
                                    entry.start_para.get_or_insert(p_idx);
                                }
                                "w:commentRangeEnd" => {
                                    entry.end_para = Some(p_idx);
                                }
                                _ => {
                                    entry.ref_para.get_or_insert(p_idx);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 {
                    if tag == "w:p" {
                        para_stack.pop();
                    } else if matches!(tag, "w:del" | "w:moveFrom") {
                        del_depth = del_depth.saturating_sub(1);
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(map)
}

fn map_pre_to_post_para_indices(
    pre_paras: &[ParagraphSpan],
    post_paras: &[ParagraphSpan],
    ops: &[(ByteSpan, usize)],
    root_shift: isize,
) -> HashMap<usize, usize> {
    let mut sorted = ops.to_vec();
    sorted.sort_by_key(|(sp, _)| (sp.start, sp.end));

    let mut prefix_deltas = Vec::with_capacity(sorted.len() + 1);
    prefix_deltas.push(0isize);
    let mut running = 0isize;
    for (sp, repl_len) in &sorted {
        running += *repl_len as isize - sp.len() as isize;
        prefix_deltas.push(running);
    }

    let post_by_start: HashMap<usize, usize> =
        post_paras.iter().map(|p| (p.span.start, p.index)).collect();

    let mut map = HashMap::with_capacity(pre_paras.len());
    for p in pre_paras {
        let count = sorted.partition_point(|(sp, _)| sp.end <= p.span.start);
        let post_start = (p.span.start as isize + prefix_deltas[count] + root_shift) as usize;
        if let Some(&post_idx) = post_by_start.get(&post_start) {
            map.insert(p.index, post_idx);
        }
    }
    map
}

struct SpliceContext {
    next_rev_id: u64,
    used_doc_para_ids: HashSet<String>,
    range_rev_map: HashMap<(bool, String), String>,
    max_bookmark_id: i64,
    used_bookmark_names: HashSet<String>,
    bm_id_map: HashMap<String, String>,
    bm_name_map: HashMap<String, String>,
    next_doc_pr_id: u64,
    docpr_id_map: HashMap<String, String>,
    from_rels: HashMap<String, RelRecord>,
    rid_map: HashMap<String, String>,
    into_max_rid: usize,
    new_rels_xml: Vec<String>,
    copied_parts: HashMap<String, String>,
    existing_parts: HashSet<String>,
    new_media_exts: Vec<String>,
}

fn scan_doc_para_ids_and_bookmarks(
    doc_xml: &str,
) -> Result<(HashSet<String>, i64, HashSet<String>), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut para_ids = HashSet::new();
    let mut max_bm_id = 0i64;
    let mut bm_names = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                "w:p" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w14:paraId"
                            || attr.key.local_name().as_ref() == "paraId"
                        {
                            let upper = wordx_span::decode_attr_lossy(&attr)
                                .trim()
                                .to_ascii_uppercase();
                            if !upper.is_empty() {
                                para_ids.insert(upper);
                            }
                        }
                    }
                }
                "w:bookmarkStart" => {
                    if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                        && let Ok(n) = id.trim().parse::<i64>()
                    {
                        max_bm_id = max_bm_id.max(n);
                    }
                    if let Some(name) = wordx_span::attr_value_lossy(e, "w:name") {
                        let clean = name.trim();
                        if !clean.is_empty() {
                            bm_names.insert(clean.to_lowercase());
                        }
                    }
                }
                "w:bookmarkEnd" => {
                    if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                        && let Ok(n) = id.trim().parse::<i64>()
                    {
                        max_bm_id = max_bm_id.max(n);
                    }
                }
                _ => {}
            },
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok((para_ids, max_bm_id, bm_names))
}

fn build_splice_context<B: MergePackageRead, R2: MergePackageRead>(
    into_pkg: &B,
    from_pkg: &R2,
    into_doc_xml: &str,
    into_idx: &DocumentIndex,
) -> Result<SpliceContext, ReviewError> {
    let (used_doc_para_ids, max_bookmark_id, used_bookmark_names) =
        scan_doc_para_ids_and_bookmarks(into_doc_xml)?;
    let mut next_doc_pr_id = next_doc_pr_id(into_doc_xml);
    for part in into_pkg.part_names() {
        if (((part.starts_with("word/header") || part.starts_with("word/footer"))
            && part.ends_with(".xml"))
            || part == "word/footnotes.xml"
            || part == "word/endnotes.xml")
            && let Ok(xml) = into_pkg.read_part_string(&part)
        {
            next_doc_pr_id = next_doc_pr_id.max(crate::figure::next_doc_pr_id(&xml));
        }
    }

    let from_rels: HashMap<String, RelRecord> = if from_pkg.has_part("word/_rels/document.xml.rels")
    {
        let rels_xml = from_pkg.read_part_string("word/_rels/document.xml.rels")?;
        parse_rels(&rels_xml)?
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect()
    } else {
        HashMap::new()
    };

    let into_max_rid = if into_pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = into_pkg.read_part_string("word/_rels/document.xml.rels")?;
        parse_rels(&rels_xml)?
            .into_iter()
            .filter_map(|r| {
                r.id.strip_prefix("rId")
                    .and_then(|s| s.parse::<usize>().ok())
            })
            .max()
            .unwrap_or(0)
    } else {
        0
    };

    Ok(SpliceContext {
        next_rev_id: into_idx.revision_stats.max_id,
        used_doc_para_ids,
        range_rev_map: HashMap::new(),
        max_bookmark_id,
        used_bookmark_names,
        bm_id_map: HashMap::new(),
        bm_name_map: HashMap::new(),
        next_doc_pr_id,
        docpr_id_map: HashMap::new(),
        from_rels,
        rid_map: HashMap::new(),
        into_max_rid,
        new_rels_xml: Vec::new(),
        copied_parts: HashMap::new(),
        existing_parts: into_pkg.part_names().into_iter().collect(),
        new_media_exts: Vec::new(),
    })
}

fn commit_splice_rels_and_content_types<B: MergePackageWrite>(
    into_pkg: &mut B,
    ctx: &SpliceContext,
) -> Result<(), ReviewError> {
    if !ctx.new_rels_xml.is_empty() {
        let rels_base = if into_pkg.has_part("word/_rels/document.xml.rels") {
            into_pkg.read_part_string("word/_rels/document.xml.rels")?
        } else {
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
        };
        let added = ctx.new_rels_xml.concat();
        let updated_rels = insert_before_closing_or_expand(
            &rels_base,
            "</Relationships>",
            "<Relationships",
            &added,
            "word/_rels/document.xml.rels",
        )?;
        verify_well_formed_xml(&updated_rels)?;
        into_pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);
    }

    if !ctx.new_media_exts.is_empty() && into_pkg.has_part("[Content_Types].xml") {
        let mut ct = into_pkg.read_part_string("[Content_Types].xml")?;
        for ext in &ctx.new_media_exts {
            let mime = match ext.to_ascii_lowercase().as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "webp" => "image/webp",
                "svg" => "image/svg+xml",
                "emf" => "image/x-emf",
                "wmf" => "image/x-wmf",
                _ => continue,
            };
            (ct, _) = ensure_image_content_type(&ct, ext, mime)?;
        }
        verify_well_formed_xml(&ct)?;
        into_pkg.set_part_string("[Content_Types].xml", &ct);
    }
    Ok(())
}

fn is_rid_attr_name(name: &str) -> bool {
    matches!(
        name,
        "r:id" | "r:embed" | "r:link" | "r:cs" | "r:dm" | "r:lo" | "r:qs" | "r:pict"
    )
}

fn alloc_unique_part_path(
    existing_parts: &mut HashSet<String>,
    src_part: &str,
) -> (String, String) {
    if !existing_parts.contains(src_part) {
        existing_parts.insert(src_part.to_string());
        let rel_target = src_part
            .strip_prefix("word/")
            .unwrap_or(src_part)
            .to_string();
        return (src_part.to_string(), rel_target);
    }
    if src_part.starts_with("word/media/") {
        let ext = src_part
            .rsplit('.')
            .next()
            .filter(|e| !e.contains('/'))
            .unwrap_or("bin");
        let existing_vec: Vec<String> = existing_parts.iter().cloned().collect();
        let (full_path, rel_target) = next_media_paths(&existing_vec, ext);
        existing_parts.insert(full_path.clone());
        return (full_path, rel_target);
    }
    let (stem, ext_dot) = match src_part.rsplit_once('.') {
        Some((s, e)) if !e.contains('/') => (s, format!(".{e}")),
        _ => (src_part, String::new()),
    };
    let mut k = 1usize;
    loop {
        let cand = format!("{stem}_m{k}{ext_dot}");
        if existing_parts.insert(cand.clone()) {
            let rel_target = cand.strip_prefix("word/").unwrap_or(&cand).to_string();
            return (cand, rel_target);
        }
        k += 1;
    }
}

fn remap_spliced_rel_id<B: MergePackageWrite, R2: MergePackageRead>(
    old_rid: &str,
    into_pkg: &mut B,
    from_pkg: &R2,
    ctx: &mut SpliceContext,
) -> Result<Option<String>, ReviewError> {
    if let Some(existing) = ctx.rid_map.get(old_rid) {
        return Ok(Some(existing.clone()));
    }
    let Some(rel) = ctx.from_rels.get(old_rid).cloned() else {
        return Ok(None);
    };

    let target = if rel.target_mode.as_deref() == Some("External") {
        rel.target.clone()
    } else {
        let src_part = resolve_rel_target("word/document.xml", &rel.target);
        if let Some(mapped_part) = ctx.copied_parts.get(&src_part) {
            mapped_part
                .strip_prefix("word/")
                .unwrap_or(mapped_part)
                .to_string()
        } else if from_pkg.has_part(&src_part) {
            let bytes = from_pkg.read_part_bytes(&src_part)?;
            let (dest_part, rel_target) =
                alloc_unique_part_path(&mut ctx.existing_parts, &src_part);
            into_pkg.set_part_bytes(&dest_part, bytes);
            if let Some((_, ext)) = dest_part.rsplit_once('.') {
                ctx.new_media_exts.push(ext.to_string());
            }
            ctx.copied_parts.insert(src_part, dest_part);
            rel_target
        } else {
            rel.target.clone()
        }
    };

    ctx.into_max_rid += 1;
    let new_rid = format!("rId{}", ctx.into_max_rid);
    let mode_attr = rel
        .target_mode
        .as_deref()
        .map(|m| format!(r#" TargetMode="{}""#, escape_xml_attr(m)))
        .unwrap_or_default();
    ctx.new_rels_xml.push(format!(
        r#"<Relationship Id="{}" Type="{}" Target="{}"{}/>"#,
        escape_xml_attr(&new_rid),
        escape_xml_attr(&rel.rel_type),
        escape_xml_attr(&target),
        mode_attr
    ));
    ctx.rid_map.insert(old_rid.to_string(), new_rid.clone());
    Ok(Some(new_rid))
}

fn prepare_spliced_paragraph<B: MergePackageWrite, R2: MergePackageRead>(
    from_p_xml: &str,
    into_para_id_raw: Option<&str>,
    into_para_id_upper: Option<&str>,
    into_pkg: &mut B,
    from_pkg: &R2,
    ctx: &mut SpliceContext,
) -> Result<String, ReviewError> {
    let (stripped, _) = strip_comments_from_document_xml(from_p_xml)?;
    let mut reader = Reader::from_str(&stripped);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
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
                let local = e.local_name();
                let local_str = local.as_ref();
                let tag = &stripped[ev_start..ev_end];

                let decoded_attrs: Vec<(String, String)> = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            a.key.as_ref().to_string(),
                            wordx_span::decode_attr_lossy(&a),
                        )
                    })
                    .collect();
                let decoded_for = |attr_name: &str, raw: &str| -> String {
                    decoded_attrs
                        .iter()
                        .find(|(k, _)| k == attr_name)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_else(|| raw.to_string())
                };

                let is_first_p = first_p && qn == "w:p";
                if is_first_p {
                    first_p = false;
                }

                let is_move_from_range =
                    matches!(qn, "w:moveFromRangeStart" | "w:moveFromRangeEnd");
                let is_move_to_range = matches!(qn, "w:moveToRangeStart" | "w:moveToRangeEnd");

                for attr in scan_tag_attributes(tag) {
                    let val_span = ByteSpan {
                        start: ev_start + attr.val_start,
                        end: ev_start + attr.val_end,
                    };
                    let decoded = decoded_for(attr.name, &tag[attr.val_start..attr.val_end]);

                    if qn == "w:p" && attr.name == "w14:paraId" {
                        let upper = decoded.trim().to_ascii_uppercase();
                        let matches_into =
                            is_first_p && into_para_id_upper.is_some_and(|ip| ip == upper);
                        if !matches_into && ctx.used_doc_para_ids.contains(&upper) {
                            let repl = if is_first_p {
                                if let Some(ip_raw) = into_para_id_raw {
                                    ip_raw.to_string()
                                } else {
                                    alloc_unique_part_para_id(&mut ctx.used_doc_para_ids)
                                }
                            } else {
                                alloc_unique_part_para_id(&mut ctx.used_doc_para_ids)
                            };
                            patches.replace(val_span, escape_xml_attr(&repl));
                        } else if !upper.is_empty() {
                            ctx.used_doc_para_ids.insert(upper);
                        }
                    } else if (is_move_from_range || is_move_to_range) && attr.name == "w:id" {
                        let key = (is_move_to_range, decoded);
                        let assigned = if let Some(existing) = ctx.range_rev_map.get(&key) {
                            existing.clone()
                        } else {
                            ctx.next_rev_id += 1;
                            let val = ctx.next_rev_id.to_string();
                            ctx.range_rev_map.insert(key, val.clone());
                            val
                        };
                        patches.replace(val_span, escape_xml_attr(&assigned));
                    } else if is_revision_id_element(qn) && attr.name == "w:id" {
                        ctx.next_rev_id += 1;
                        patches.replace(val_span, ctx.next_rev_id.to_string());
                    } else if matches!(qn, "w:bookmarkStart" | "w:bookmarkEnd")
                        && attr.name == "w:id"
                    {
                        let new_id = if let Some(existing) = ctx.bm_id_map.get(&decoded) {
                            existing.clone()
                        } else {
                            ctx.max_bookmark_id += 1;
                            let assigned = ctx.max_bookmark_id.to_string();
                            ctx.bm_id_map.insert(decoded, assigned.clone());
                            assigned
                        };
                        patches.replace(val_span, new_id);
                    } else if qn == "w:bookmarkStart" && attr.name == "w:name" {
                        let clean = decoded.trim();
                        if !clean.is_empty() {
                            let target_name = alloc_bookmark_name_mapping(ctx, clean);
                            if target_name != clean {
                                patches.replace(val_span, escape_xml_attr(&target_name));
                            }
                        }
                    } else if qn == "w:hyperlink" && attr.name == "w:anchor" {
                        let clean = decoded.trim();
                        if let Some(mapped) = ctx.bm_name_map.get(&clean.to_lowercase())
                            && !mapped.eq_ignore_ascii_case(clean)
                        {
                            patches.replace(val_span, escape_xml_attr(mapped));
                        }
                    } else if local_str == "docPr"
                        && (attr.name == "id" || attr.name.ends_with(":id"))
                    {
                        let new_id = if let Some(existing) = ctx.docpr_id_map.get(&decoded) {
                            existing.clone()
                        } else {
                            let assigned = ctx.next_doc_pr_id.to_string();
                            ctx.next_doc_pr_id += 1;
                            ctx.docpr_id_map.insert(decoded, assigned.clone());
                            assigned
                        };
                        patches.replace(val_span, new_id);
                    } else if is_rid_attr_name(attr.name)
                        && let Some(new_rid) =
                            remap_spliced_rel_id(&decoded, into_pkg, from_pkg, ctx)?
                    {
                        patches.replace(val_span, escape_xml_attr(&new_rid));
                    }
                }
            }
            _ => {}
        }
    }

    patches.apply(&stripped).map_err(ReviewError::from)
}

fn alloc_bookmark_name_mapping(ctx: &mut SpliceContext, clean: &str) -> String {
    let lower = clean.to_lowercase();
    if let Some(mapped) = ctx.bm_name_map.get(&lower) {
        return mapped.clone();
    }
    let assigned = if ctx.used_bookmark_names.insert(lower.clone()) {
        clean.to_string()
    } else {
        let mut k = 1usize;
        loop {
            let c = format!("{clean}_m{k}");
            if ctx.used_bookmark_names.insert(c.to_lowercase()) {
                break c;
            }
            k += 1;
        }
    };
    ctx.bm_name_map.insert(lower, assigned.clone());
    assigned
}

fn preallocate_spliced_bookmark_names(
    from_doc_xml: &str,
    from_idx: &DocumentIndex,
    splice_targets: &[(usize, usize)],
    ctx: &mut SpliceContext,
) -> Result<(), ReviewError> {
    for &(_, f_i) in splice_targets {
        let from_p_xml = from_idx.paragraphs[f_i].span.slice(from_doc_xml);
        let mut reader = Reader::from_str(from_p_xml);
        reader.config_mut().trim_text(false);
        loop {
            match reader.read_event() {
                Ok(Event::Eof) => break,
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                    if e.name().as_ref() == "w:bookmarkStart" =>
                {
                    if let Some(name) = wordx_span::attr_value_lossy(e, "w:name") {
                        let clean = name.trim();
                        if !clean.is_empty() {
                            alloc_bookmark_name_mapping(ctx, clean);
                        }
                    }
                }
                Err(e) => return Err(ReviewError::Xml(e.to_string())),
                _ => {}
            }
        }
    }
    Ok(())
}

fn alloc_unique_part_para_id(used: &mut HashSet<String>) -> String {
    let hint = used.len() as u64 + 1;
    alloc_unique_hex_id(used, hint ^ 0x51A7_0001)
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
    into_comment_markers: &HashMap<String, CommentSpanInfo>,
    reanchor_cids: &HashSet<String>,
) -> Result<(bool, usize, usize), ReviewError>
where
    B: MergePackageWrite,
    R2: MergePackageRead,
{
    let mut doc_changed = false;

    // First re-anchor any `into` comment ID markers stripped during Phase 1 (preserving multi-para spans).
    if !reanchor_cids.is_empty() {
        let cur_idx = DocumentIndex::parse(into_doc_xml)?;
        let cur_markers = scan_comment_marker_locations(into_doc_xml)?;
        let mut re_starts: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        let mut re_ends: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        let mut re_refs: BTreeMap<usize, Vec<String>> = BTreeMap::new();

        for cid in reanchor_cids {
            let Some(orig) = into_comment_markers.get(cid) else {
                continue;
            };
            let cur = cur_markers.get(cid);
            if let Some(sp) = orig.start_para
                && cur.and_then(|c| c.start_para).is_none()
            {
                re_starts.entry(sp).or_default().push(cid.clone());
            }
            if let Some(ep) = orig.end_para
                && cur.and_then(|c| c.end_para).is_none()
            {
                re_ends.entry(ep).or_default().push(cid.clone());
            }
            if let Some(rp) = orig.ref_para
                && cur.and_then(|c| c.ref_para).is_none()
            {
                re_refs.entry(rp).or_default().push(cid.clone());
            }
        }
        if !re_starts.is_empty() || !re_ends.is_empty() || !re_refs.is_empty() {
            *into_doc_xml = anchor_comment_markers_on_paragraphs(
                into_doc_xml,
                &cur_idx,
                &re_starts,
                &re_ends,
                &re_refs,
            )?;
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

    let from_markers = scan_comment_marker_locations(from_doc_xml)?;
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
        Some(xml) => parse_comments_full(xml, into_doc_xml, into_ext_xml.as_deref())?,
        None => Vec::new(),
    };
    let into_idx = DocumentIndex::parse(into_doc_xml)?;

    let mut existing_keys: HashMap<(Option<usize>, String, String, String), Option<String>> =
        HashMap::new();
    for c in &into_comments {
        existing_keys.insert(
            (c.para_idx, c.author.clone(), c.date.clone(), c.text.clone()),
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
    let mut import_starts: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut import_ends: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut import_refs: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    for c in &from_comments {
        let marker = from_markers.get(&c.id);
        let Some(from_start_para) = marker
            .and_then(|m| m.start_para)
            .or(c.para_idx)
            .or_else(|| from_ref_para.get(&c.id).copied())
        else {
            continue;
        };
        let Some(&into_start_para) = from_to_into_para.get(&from_start_para) else {
            continue;
        };
        let into_end_para = marker
            .and_then(|m| m.end_para)
            .and_then(|fp| from_to_into_para.get(&fp).copied())
            .unwrap_or(into_start_para);
        let into_ref_para = marker
            .and_then(|m| m.ref_para)
            .and_then(|fp| from_to_into_para.get(&fp).copied())
            .unwrap_or(into_end_para);

        let key = (
            Some(into_start_para),
            c.author.clone(),
            c.date.clone(),
            c.text.clone(),
        );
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
        let new_id_str = new_id.to_string();
        import_starts
            .entry(into_start_para)
            .or_default()
            .push(new_id_str.clone());
        import_ends
            .entry(into_end_para)
            .or_default()
            .push(new_id_str.clone());
        import_refs
            .entry(into_ref_para)
            .or_default()
            .push(new_id_str);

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

    *into_doc_xml = anchor_comment_markers_on_paragraphs(
        into_doc_xml,
        &into_idx,
        &import_starts,
        &import_ends,
        &import_refs,
    )?;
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

fn anchor_comment_markers_on_paragraphs(
    doc_xml: &str,
    idx: &DocumentIndex,
    starts_by_para: &BTreeMap<usize, Vec<String>>,
    ends_by_para: &BTreeMap<usize, Vec<String>>,
    refs_by_para: &BTreeMap<usize, Vec<String>>,
) -> Result<String, ReviewError> {
    let mut para_indices: BTreeSet<usize> = BTreeSet::new();
    para_indices.extend(starts_by_para.keys().copied());
    para_indices.extend(ends_by_para.keys().copied());
    para_indices.extend(refs_by_para.keys().copied());

    let mut patches = PatchSet::new();

    for para_idx in para_indices {
        let para = idx.paragraphs.get(para_idx).ok_or_else(|| {
            ReviewError::Edit(format!(
                "comment target paragraph p{para_idx} out of bounds (len={})",
                idx.paragraphs.len()
            ))
        })?;
        let mut starts = String::new();
        if let Some(cids) = starts_by_para.get(&para_idx) {
            for cid in cids {
                starts.push_str(&format!(r#"<w:commentRangeStart w:id="{cid}"/>"#));
            }
        }
        let mut ends = String::new();
        if let Some(cids) = ends_by_para.get(&para_idx) {
            for cid in cids {
                ends.push_str(&format!(r#"<w:commentRangeEnd w:id="{cid}"/>"#));
            }
        }
        if let Some(cids) = refs_by_para.get(&para_idx) {
            for cid in cids {
                ends.push_str(&format!(r#"<w:r><w:commentReference w:id="{cid}"/></w:r>"#));
            }
        }
        if starts.is_empty() && ends.is_empty() {
            continue;
        }

        let p_xml = para.span.slice(doc_xml);
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            let start_offset = para.p_pr_end.unwrap_or_else(|| {
                para.span.start + find_open_tag_end(p_xml).map(|i| i + 1).unwrap_or(0)
            });
            let end_offset = para.span.start + rel_close;
            if start_offset == end_offset {
                patches.insert_at(start_offset, format!("{starts}{ends}"));
            } else {
                if !starts.is_empty() {
                    patches.insert_at(start_offset, starts);
                }
                if !ends.is_empty() {
                    patches.insert_at(end_offset, ends);
                }
            }
        } else if let Some(open_prefix) = p_xml.trim_end().strip_suffix("/>") {
            patches.replace(para.span, format!("{open_prefix}>{starts}{ends}</w:p>"));
        } else {
            return Err(ReviewError::Xml("malformed <w:p> element".into()));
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

    fn wrap_textbox_doc(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>{body}</w:body></w:document>"#
        )
    }

    fn build_plain_manuscript_workload(
        total_paras: usize,
        edited_paras: usize,
    ) -> (MemPkg, MemPkg, MemPkg) {
        let mut base_body = String::with_capacity(total_paras * 96);
        let mut into_body = String::with_capacity(total_paras * 96);
        let mut from_body = String::with_capacity(total_paras * 140);
        let stride = (total_paras / edited_paras.max(1)).max(1);
        let mut rev_id = 1usize;
        let mut edited = 0usize;

        for i in 0..total_paras {
            let pid = format!("{:08X}", i + 1);
            let base_p = format!(
                r#"<w:p w14:paraId="{pid}"><w:r><w:t>Paragraph {i} baseline prose.</w:t></w:r></w:p>"#
            );
            base_body.push_str(&base_p);
            into_body.push_str(&base_p);
            if edited < edited_paras && i % stride == 0 {
                from_body.push_str(&format!(
                    r#"<w:p w14:paraId="{pid}"><w:r><w:t xml:space="preserve">Paragraph {i} </w:t></w:r><w:ins w:id="{rev_id}" w:author="Coauthor" w:date="2026-12-01T00:00:00Z"><w:r><w:t>revised </w:t></w:r></w:ins><w:r><w:t>baseline prose.</w:t></w:r></w:p>"#
                ));
                rev_id += 1;
                edited += 1;
            } else {
                from_body.push_str(&base_p);
            }
        }

        let base_doc = wrap_doc(&base_body);
        let into_doc = wrap_doc(&into_body);
        let from_doc = wrap_doc(&from_body);
        (
            MemPkg::with_xml(&[("word/document.xml", &base_doc)]),
            MemPkg::with_xml(&[
                ("word/document.xml", &into_doc),
                ("[Content_Types].xml", CT_MIN),
                ("word/_rels/document.xml.rels", RELS_MIN),
            ]),
            MemPkg::with_xml(&[("word/document.xml", &from_doc)]),
        )
    }

    fn build_textbox_manuscript_workload(
        total_paras: usize,
        outer_with_txbx: usize,
        txbx_per_outer: usize,
        edited_paras: usize,
    ) -> (MemPkg, MemPkg, MemPkg) {
        let plain_paras = total_paras.saturating_sub(outer_with_txbx * (1 + txbx_per_outer));
        let mut base_body = String::with_capacity(total_paras * 140);
        let mut into_body = String::with_capacity(total_paras * 140);
        let mut from_body = String::with_capacity(total_paras * 180);
        let mut next_pid = 1usize;
        let mut rev_id = 1usize;
        let mut edited = 0usize;

        // Edit half of the outer-with-textbox paragraphs (exercising outer splice + post-splice
        // textbox remapping) and remaining edits across plain paragraphs.
        let edit_outers = (outer_with_txbx / 2).min(edited_paras);
        for o in 0..outer_with_txbx {
            let outer_pid = format!("{next_pid:08X}");
            next_pid += 1;
            let mut inner_xml = String::new();
            for k in 0..txbx_per_outer {
                let in_pid = format!("{next_pid:08X}");
                next_pid += 1;
                inner_xml.push_str(&format!(
                    r#"<w:p w14:paraId="{in_pid}"><w:r><w:t>Figure {o} note {k}.</w:t></w:r></w:p>"#
                ));
            }
            let base_outer = format!(
                r#"<w:p w14:paraId="{outer_pid}"><w:r><w:t>Figure {o} caption.</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="{}" name="Txbx{o}"/><wps:wsp><wps:txbx><w:txbxContent>{inner_xml}</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
                o + 1
            );
            base_body.push_str(&base_outer);
            into_body.push_str(&base_outer);
            if o < edit_outers {
                from_body.push_str(&format!(
                    r#"<w:p w14:paraId="{outer_pid}"><w:r><w:t xml:space="preserve">Figure {o} </w:t></w:r><w:ins w:id="{rev_id}" w:author="Coauthor" w:date="2026-12-01T00:00:00Z"><w:r><w:t>updated </w:t></w:r></w:ins><w:r><w:t>caption.</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="{}" name="Txbx{o}"/><wps:wsp><wps:txbx><w:txbxContent>{inner_xml}</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
                    o + 1
                ));
                rev_id += 1;
                edited += 1;
            } else {
                from_body.push_str(&base_outer);
            }
        }

        let remaining_edits = edited_paras.saturating_sub(edited);
        let stride = (plain_paras / remaining_edits.max(1)).max(1);
        for i in 0..plain_paras {
            let pid = format!("{next_pid:08X}");
            next_pid += 1;
            let base_p = format!(
                r#"<w:p w14:paraId="{pid}"><w:r><w:t>Body paragraph {i} text.</w:t></w:r></w:p>"#
            );
            base_body.push_str(&base_p);
            into_body.push_str(&base_p);
            if edited < edited_paras && i % stride == 0 {
                from_body.push_str(&format!(
                    r#"<w:p w14:paraId="{pid}"><w:r><w:t xml:space="preserve">Body paragraph {i} </w:t></w:r><w:ins w:id="{rev_id}" w:author="Coauthor" w:date="2026-12-01T00:00:00Z"><w:r><w:t>revised </w:t></w:r></w:ins><w:r><w:t>text.</w:t></w:r></w:p>"#
                ));
                rev_id += 1;
                edited += 1;
            } else {
                from_body.push_str(&base_p);
            }
        }

        let base_doc = wrap_textbox_doc(&base_body);
        let into_doc = wrap_textbox_doc(&into_body);
        let from_doc = wrap_textbox_doc(&from_body);
        (
            MemPkg::with_xml(&[("word/document.xml", &base_doc)]),
            MemPkg::with_xml(&[
                ("word/document.xml", &into_doc),
                ("[Content_Types].xml", CT_MIN),
                ("word/_rels/document.xml.rels", RELS_MIN),
            ]),
            MemPkg::with_xml(&[("word/document.xml", &from_doc)]),
        )
    }

    #[test]
    fn align_base_to_target_duplicate_para_id_matches_first_unused() {
        let base_doc = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="abcd0001"><w:r><w:t>First dup</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="ABCD0001"><w:r><w:t>Second dup</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="abcd0001"><w:r><w:t>Third dup</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:r><w:t>Outer</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="ABCD0001"><w:r><w:t>Inner dup</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        ));
        let target_doc = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="ABCD0001"><w:r><w:t>Target A</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000099"><w:r><w:t>Unrelated</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="abcd0001"><w:r><w:t>Target B</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:r><w:t>Outer</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="abcd0001"><w:r><w:t>Inner target</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        ));

        let base_idx = DocumentIndex::parse(&base_doc).unwrap();
        let target_idx = DocumentIndex::parse(&target_doc).unwrap();
        let aligned = align_base_to_target(&base_idx.paragraphs, &target_idx.paragraphs);

        // First two outer duplicates consume target indices 0 and 2 in order;
        // third outer duplicate must NOT steal the textbox paragraph (index 4).
        assert_eq!(aligned[0], Some(0));
        assert_eq!(aligned[1], Some(2));
        assert_eq!(aligned[2], None);
        assert_eq!(aligned[3], Some(3));
        assert_eq!(aligned[4], Some(4));
    }

    #[test]
    fn align_base_to_target_pass2_tie_breaking_by_tier_nearest_and_lowest_index() {
        // Test equidistant tie-breaking (lowest t_i wins) and nearest-index preference.
        let base_doc = wrap_doc(concat!(
            r#"<w:p w14:paraId="B0000000"><w:r><w:t>Anchor zero</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="B0000001"><w:r><w:t>Anchor one</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="B0000002"><w:r><w:t>Repeated line</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="B0000003"><w:r><w:t>Repeated line</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="B0000004"><w:r><w:t>Tier test</w:t></w:r></w:p>"#,
        ));
        let target_doc = wrap_doc(concat!(
            r#"<w:p w14:paraId="T0000000"><w:r><w:t>Other zero</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="T0000001"><w:r><w:t>Repeated line</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="T0000002"><w:r><w:t>Other two</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="T0000003"><w:r><w:t>Repeated line</w:t></w:r></w:p>"#,
            // Closer to b_i=4, matches only via original_text (Tier 1).
            r#"<w:p w14:paraId="T0000004"><w:del w:id="1" w:author="A" w:date="2026-12-01T00:00:00Z"><w:r><w:delText>Tier test</w:delText></w:r></w:del><w:ins w:id="2" w:author="A" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Changed</w:t></w:r></w:ins></w:p>"#,
            // Farther from b_i=4, matches via final_text (Tier 0) -> must beat Tier 1.
            r#"<w:p w14:paraId="T0000005"><w:r><w:t>Tier test</w:t></w:r></w:p>"#,
        ));

        let base_idx = DocumentIndex::parse(&base_doc).unwrap();
        let target_idx = DocumentIndex::parse(&target_doc).unwrap();
        let aligned = align_base_to_target(&base_idx.paragraphs, &target_idx.paragraphs);

        // b_i=2 has equidistant candidates t_i=1 (dist 1) and t_i=3 (dist 1) -> lowest t_i=1 wins.
        assert_eq!(aligned[2], Some(1));
        // b_i=3 then gets the remaining unused candidate t_i=3.
        assert_eq!(aligned[3], Some(3));
        // b_i=4 prefers Tier 0 (t_i=5) over closer Tier 1 (t_i=4).
        assert_eq!(aligned[4], Some(5));
    }

    #[test]
    fn merge_feedback_outer_vs_textbox_conflict_and_nested_skip() {
        // Case 1: `from` edits outer paragraph while `into` edits descendant textbox paragraph -> conflict.
        let base_doc = wrap_textbox_doc(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:r><w:t>Inner text</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        );
        let into_doc = wrap_textbox_doc(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:ins w:id="1" w:author="AuthorA" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Into </w:t></w:r></w:ins><w:r><w:t>Inner text</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        );
        let from_doc = wrap_textbox_doc(
            r#"<w:p w14:paraId="00000001"><w:ins w:id="1" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>From </w:t></w:r></w:ins><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:r><w:t>Inner text</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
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
        assert_eq!(rep.merged_paragraphs, 0);
        assert_eq!(rep.conflicts.len(), 1);
        assert_eq!(rep.conflicts[0].para_idx, 0);
        assert_eq!(rep.conflicts[0].para_id.as_deref(), Some("00000001"));

        // Case 2: `from` edits both outer and inner while `into` edits neither -> outer spliced once,
        // inner skipped so no overlapping patch is scheduled.
        let from_both_doc = wrap_textbox_doc(
            r#"<w:p w14:paraId="00000001"><w:ins w:id="1" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>From </w:t></w:r></w:ins><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:ins w:id="2" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>From </w:t></w:r></w:ins><w:r><w:t>Inner text</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        );
        let mut into_clean = MemPkg::with_xml(&[("word/document.xml", &base_doc)]);
        let from_both_pkg = MemPkg::with_xml(&[("word/document.xml", &from_both_doc)]);
        let rep2 = merge_coauthor_feedback(
            &base_pkg,
            &mut into_clean,
            &from_both_pkg,
            &MergeFeedbackOptions::default(),
        )
        .unwrap();
        assert_eq!(rep2.merged_paragraphs, 1);
        assert!(rep2.conflicts.is_empty());
        let merged = into_clean.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&merged).unwrap();
        assert_eq!(idx.paragraphs[0].final_text, "From Outer text");
        assert_eq!(idx.paragraphs[1].final_text, "From Inner text");
    }

    #[test]
    fn merge_feedback_remaps_post_splice_textboxes_with_matching_and_fallback_para_ids() {
        // Direct verification of `remap_replaced_outer_textboxes`:
        // - matching paraId (case-insensitive) wins over position and preserves first duplicate
        // - unmatched paraId falls back to clamped positional inner index
        // - removed textbox falls back to `post_outer_i`
        let into_xml = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer 1</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p w14:paraId="00000010"><w:r><w:t>Inner match</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000011"><w:r><w:t>Inner fallback</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:r><w:t>Outer 2</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="2" name="T2"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p w14:paraId="00000020"><w:r><w:t>Removed inner</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        ));
        let post_xml = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer 1 post</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p w14:paraId="00000099"><w:r><w:t>New first</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000010"><w:r><w:t>Moved match first</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000010"><w:r><w:t>Moved match dup</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000002"><w:r><w:t>Outer 2 no txbx</w:t></w:r></w:p>"#,
        ));
        let into_idx = DocumentIndex::parse(&into_xml).unwrap();
        let post_idx = DocumentIndex::parse(&post_xml).unwrap();
        let into_containment = TextboxContainmentIndex::build(&into_idx.paragraphs);
        let mut orig_to_post: HashMap<usize, usize> = HashMap::from([(0, 0), (3, 4)]);
        let mut from_to_into: HashMap<usize, usize> = HashMap::new();

        remap_replaced_outer_textboxes(
            &[(0, 0), (3, 4)],
            &into_idx.paragraphs,
            &post_idx.paragraphs,
            &post_idx.paragraphs,
            &into_containment,
            &mut orig_to_post,
            &mut from_to_into,
        );

        // orig inner 1 (paraId 00000010) matches first post inner with 00000010 (index 2, not dup 3).
        assert_eq!(orig_to_post.get(&1), Some(&2));
        // orig inner 2 (pos 1, unmatched paraId 00000011) falls back to p_inners[1] (index 2).
        assert_eq!(orig_to_post.get(&2), Some(&2));
        // orig inner 4 under outer 3 whose textbox was removed falls back to post_outer_i (index 4).
        assert_eq!(orig_to_post.get(&4), Some(&4));
        // from_to_into maps f_inners -> p_inners positionally.
        assert_eq!(from_to_into.get(&1), Some(&1));
        assert_eq!(from_to_into.get(&2), Some(&2));
        assert_eq!(from_to_into.get(&3), Some(&3));

        // End-to-end verification through `merge_coauthor_feedback`: existing comments on inner
        // textbox paragraphs are reanchored cleanly and imported comments land on the right inner.
        let base_doc = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer caption</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p w14:paraId="00000010"><w:r><w:t>Inner A</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000011"><w:r><w:t>Inner B</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        ));
        let into_doc = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer caption</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p w14:paraId="00000010"><w:commentRangeStart w:id="1"/><w:r><w:t>Inner A</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000011"><w:commentRangeStart w:id="2"/><w:r><w:t>Inner B</w:t></w:r><w:commentRangeEnd w:id="2"/><w:r><w:commentReference w:id="2"/></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        ));
        let into_comments = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:comment w:id="1" w:author="AuthorA" w:date="2026-12-01T00:00:00Z" w:initials="AA"><w:p w14:paraId="11111111"><w:r><w:t>Keep on first inner</w:t></w:r></w:p></w:comment><w:comment w:id="2" w:author="AuthorA" w:date="2026-12-01T00:00:00Z" w:initials="AA"><w:p w14:paraId="22222222"><w:r><w:t>Keep on second inner</w:t></w:r></w:p></w:comment></w:comments>"#;
        let from_doc = wrap_textbox_doc(concat!(
            r#"<w:p w14:paraId="00000001"><w:ins w:id="1" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Updated </w:t></w:r></w:ins><w:r><w:t>Outer caption</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="T1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p w14:paraId="00000099"><w:commentRangeStart w:id="9"/><w:r><w:t>Inner A</w:t></w:r><w:commentRangeEnd w:id="9"/><w:r><w:commentReference w:id="9"/></w:r></w:p>"#,
            r#"<w:p w14:paraId="00000011"><w:r><w:t>Inner B</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        ));
        let from_comments = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:comment w:id="9" w:author="AuthorB" w:date="2026-12-01T01:00:00Z" w:initials="AB"><w:p w14:paraId="33333333"><w:r><w:t>From comment on inner</w:t></w:r></w:p></w:comment></w:comments>"#;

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
            &MergeFeedbackOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.merged_paragraphs, 1);
        assert!(rep.conflicts.is_empty());
        assert_eq!(rep.comments_imported, 1);

        let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
        let cxml = into_pkg.read_part_string("word/comments.xml").unwrap();
        let parsed = parse_comments_with_anchors(&cxml, &merged_doc).unwrap();
        assert_eq!(parsed.len(), 3);
        let c1 = parsed
            .iter()
            .find(|c| c.text == "Keep on first inner")
            .unwrap();
        assert_eq!(c1.para_idx, Some(1));
        let c2 = parsed
            .iter()
            .find(|c| c.text == "Keep on second inner")
            .unwrap();
        assert_eq!(c2.para_idx, Some(2));
        let c3 = parsed
            .iter()
            .find(|c| c.text == "From comment on inner")
            .unwrap();
        assert_eq!(c3.para_idx, Some(1));
    }

    #[test]
    fn merge_feedback_scales_on_2000_paragraph_plain_and_textbox_manuscripts() {
        let (base_plain, mut into_plain, from_plain) = build_plain_manuscript_workload(2_000, 500);
        let rep_plain = merge_coauthor_feedback(
            &base_plain,
            &mut into_plain,
            &from_plain,
            &MergeFeedbackOptions::default(),
        )
        .unwrap();
        assert_eq!(rep_plain.merged_paragraphs, 500);
        assert!(rep_plain.conflicts.is_empty());
        let plain_merged = into_plain.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&plain_merged).unwrap();

        let (base_txbx, mut into_txbx, from_txbx) =
            build_textbox_manuscript_workload(2_000, 200, 5, 500);
        let rep_txbx = merge_coauthor_feedback(
            &base_txbx,
            &mut into_txbx,
            &from_txbx,
            &MergeFeedbackOptions::default(),
        )
        .unwrap();
        assert_eq!(rep_txbx.merged_paragraphs, 500);
        assert!(rep_txbx.conflicts.is_empty());
        let txbx_merged = into_txbx.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&txbx_merged).unwrap();
    }

    #[test]
    #[ignore = "timing benchmark; run with cargo test -p wordx-review --release -- --ignored --nocapture"]
    fn bench_merge_coauthor_feedback_scaling() {
        use std::time::Instant;

        let samples = 5usize;
        for &n in &[1_000usize, 2_000, 4_000] {
            let edits = n / 4;
            let (base_plain, into_plain_tpl, from_plain) =
                build_plain_manuscript_workload(n, edits);
            let mut plain_times = Vec::with_capacity(samples);
            for _ in 0..samples {
                let mut into_pkg = into_plain_tpl.clone();
                let t0 = Instant::now();
                let rep = merge_coauthor_feedback(
                    &base_plain,
                    &mut into_pkg,
                    &from_plain,
                    &MergeFeedbackOptions::default(),
                )
                .unwrap();
                plain_times.push(t0.elapsed());
                assert_eq!(rep.merged_paragraphs, edits);
                assert!(rep.conflicts.is_empty());
            }
            plain_times.sort();
            let plain_med = plain_times[samples / 2];

            let outers = n / 10;
            let (base_txbx, into_txbx_tpl, from_txbx) =
                build_textbox_manuscript_workload(n, outers, 5, edits);
            let mut txbx_times = Vec::with_capacity(samples);
            for _ in 0..samples {
                let mut into_pkg = into_txbx_tpl.clone();
                let t0 = Instant::now();
                let rep = merge_coauthor_feedback(
                    &base_txbx,
                    &mut into_pkg,
                    &from_txbx,
                    &MergeFeedbackOptions::default(),
                )
                .unwrap();
                txbx_times.push(t0.elapsed());
                assert_eq!(rep.merged_paragraphs, edits);
                assert!(rep.conflicts.is_empty());
            }
            txbx_times.sort();
            let txbx_med = txbx_times[samples / 2];

            eprintln!(
                "N={n:4} edits={edits:4} | plain_median={:8.2?} | textbox_median={:8.2?}",
                plain_med, txbx_med
            );
        }
    }
}
