use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::style::extract_cloned_para_style_template;
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, EditableRun, OMML_NS_URI, ParagraphSpan, PatchSet,
    ensure_part_xmlns, extract_editable_clusters_with_context, extract_para_style_template,
    inject_ppr_revision_marker,
};

use crate::track::build_run_with_rpr_xml as build_run_with_rpr;
use crate::{ReviewError, TrackChangeBuilder};

/// Summary of paragraph and word-level redlines produced by `diff_documents`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffReport {
    pub author: String,
    pub date_iso: String,
    pub paragraphs_unchanged: usize,
    pub paragraphs_modified: usize,
    pub paragraphs_inserted: usize,
    pub paragraphs_deleted: usize,
    pub insertions: usize,
    pub deletions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlignOp {
    Equal(usize, usize),
    Modify(usize, usize),
    Delete(usize),
    Insert(usize),
}

#[derive(Debug, Clone)]
pub(crate) enum DiffSpan {
    Equal {
        old_start: usize,
        old_end: usize,
        new_start: usize,
        new_end: usize,
    },
    Delete {
        old_start: usize,
        old_end: usize,
    },
    Insert {
        new_start: usize,
        new_end: usize,
    },
}

/// Computes a paragraph-aligned, word-level Track Changes redline diff between
/// `old_doc_xml` and `new_doc_xml`, splicing `<w:ins>` and `<w:del>` onto `old_doc_xml`
/// via `PatchSet` while preserving the root `<w:document ...>` tag, styles, `<m:oMath>`,
/// drawings, and Zotero/EndNote fields strictly outside revision wrappers.
pub fn diff_documents(
    old_doc_xml: &str,
    new_doc_xml: &str,
    author: &str,
    date_iso: Option<&str>,
) -> Result<(String, DiffReport), ReviewError> {
    let old_idx = DocumentIndex::parse(old_doc_xml)?;
    let new_idx = DocumentIndex::parse(new_doc_xml)?;

    let resolved_date = date_iso
        .map(|s| s.to_string())
        .unwrap_or_else(crate::time_util::utc_now_iso8601);

    let max_id = old_idx
        .revision_stats
        .max_id
        .max(new_idx.revision_stats.max_id);
    let mut tb = TrackChangeBuilder::new(author, &resolved_date, max_id);
    let mut bm_remapper = BookmarkRemapper::from_index(&old_idx);
    let mut patches = PatchSet::new();

    let mut report = DiffReport {
        author: author.to_string(),
        date_iso: resolved_date.clone(),
        ..Default::default()
    };

    // 1. Align and diff top-level body paragraphs (not in tables or textboxes).
    let old_body: Vec<&ParagraphSpan> = old_idx
        .paragraphs
        .iter()
        .filter(|p| !p.in_table && !p.in_textbox)
        .collect();
    let new_body: Vec<&ParagraphSpan> = new_idx
        .paragraphs
        .iter()
        .filter(|p| !p.in_table && !p.in_textbox)
        .collect();

    let ops = align_paragraphs(&old_body, &new_body);
    let mut pending_inserts: Vec<&ParagraphSpan> = Vec::new();
    let mut body_trailing_inserts: Vec<&ParagraphSpan> = Vec::new();

    // Precompute next old paragraph start for insertion placement.
    let mut op_idx = 0usize;
    while op_idx < ops.len() {
        match ops[op_idx] {
            AlignOp::Insert(ni) => {
                pending_inserts.push(new_body[ni]);
            }
            AlignOp::Equal(oi, _ni) => {
                if !pending_inserts.is_empty() {
                    emit_inserted_paragraphs(
                        new_doc_xml,
                        &pending_inserts,
                        old_body[oi].span.start,
                        &mut patches,
                        &mut tb,
                        &mut bm_remapper,
                        author,
                        &resolved_date,
                        &mut report,
                    )?;
                    pending_inserts.clear();
                }
                report.paragraphs_unchanged += 1;
            }
            AlignOp::Modify(oi, ni) => {
                if !pending_inserts.is_empty() {
                    emit_inserted_paragraphs(
                        new_doc_xml,
                        &pending_inserts,
                        old_body[oi].span.start,
                        &mut patches,
                        &mut tb,
                        &mut bm_remapper,
                        author,
                        &resolved_date,
                        &mut report,
                    )?;
                    pending_inserts.clear();
                }
                let changed = diff_paragraph_pair(
                    old_doc_xml,
                    new_doc_xml,
                    &old_idx,
                    &new_idx,
                    old_body[oi],
                    new_body[ni],
                    &mut patches,
                    &mut tb,
                    &mut report,
                )?;
                if changed {
                    report.paragraphs_modified += 1;
                } else {
                    report.paragraphs_unchanged += 1;
                }
            }
            AlignOp::Delete(oi) => {
                if !pending_inserts.is_empty() {
                    emit_inserted_paragraphs(
                        new_doc_xml,
                        &pending_inserts,
                        old_body[oi].span.start,
                        &mut patches,
                        &mut tb,
                        &mut bm_remapper,
                        author,
                        &resolved_date,
                        &mut report,
                    )?;
                    pending_inserts.clear();
                }
                mark_paragraph_deleted(
                    old_doc_xml,
                    &old_idx,
                    old_body[oi],
                    &mut patches,
                    &mut tb,
                    author,
                    &resolved_date,
                    &mut report,
                )?;
                report.paragraphs_deleted += 1;
            }
        }
        op_idx += 1;
    }

    if !pending_inserts.is_empty() {
        body_trailing_inserts.extend(pending_inserts);
    }

    if !body_trailing_inserts.is_empty() {
        let mut combined = String::new();
        for np in &body_trailing_inserts {
            combined.push_str(&build_inserted_paragraph_xml(
                new_doc_xml,
                np,
                &mut tb,
                &mut bm_remapper,
                author,
                &resolved_date,
                &mut report.insertions,
            )?);
            report.paragraphs_inserted += 1;
        }
        insert_before_body_end(old_doc_xml, &combined, &mut patches)?;
    }

    // 2. Diff matched table cell paragraphs safely in-place (never breaking <w:tc> structure).
    diff_table_paragraphs(
        old_doc_xml,
        new_doc_xml,
        &old_idx,
        &new_idx,
        &mut patches,
        &mut tb,
        &mut report,
    )?;

    if patches.is_empty() {
        return Ok((old_doc_xml.to_string(), report));
    }

    let updated = patches.apply(old_doc_xml)?;
    let updated = if updated.contains("<m:") {
        ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI)?
    } else {
        updated
    };
    Ok((updated, report))
}

fn diff_table_paragraphs(
    old_doc_xml: &str,
    new_doc_xml: &str,
    old_idx: &DocumentIndex,
    new_idx: &DocumentIndex,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    report: &mut DiffReport,
) -> Result<(), ReviewError> {
    let shared_tables = old_idx.tables.len().min(new_idx.tables.len());
    if shared_tables == 0 {
        return Ok(());
    }

    let mut old_by_table: Vec<Vec<&ParagraphSpan>> = vec![Vec::new(); shared_tables];
    for p in &old_idx.paragraphs {
        if p.in_table
            && !p.in_textbox
            && let Some(tbl_i) = p.table_idx
            && let Some(bucket) = old_by_table.get_mut(tbl_i)
        {
            bucket.push(p);
        }
    }

    let mut new_by_table: Vec<Vec<&ParagraphSpan>> = vec![Vec::new(); shared_tables];
    for p in &new_idx.paragraphs {
        if p.in_table
            && !p.in_textbox
            && let Some(tbl_i) = p.table_idx
            && let Some(bucket) = new_by_table.get_mut(tbl_i)
        {
            bucket.push(p);
        }
    }

    for (old_paras, new_paras) in old_by_table.iter().zip(&new_by_table) {
        if old_paras.is_empty() || new_paras.is_empty() {
            continue;
        }
        let mut old_cells: HashMap<(Option<usize>, Option<usize>), Vec<&ParagraphSpan>> =
            HashMap::new();
        let mut new_cells: HashMap<(Option<usize>, Option<usize>), Vec<&ParagraphSpan>> =
            HashMap::new();

        for &p in old_paras {
            old_cells.entry((p.row_idx, p.col_idx)).or_default().push(p);
        }
        for &p in new_paras {
            new_cells.entry((p.row_idx, p.col_idx)).or_default().push(p);
        }

        let mut keys: Vec<(Option<usize>, Option<usize>)> = old_cells.keys().copied().collect();
        keys.sort();
        for key in keys {
            let Some(op_list) = old_cells.get(&key) else {
                continue;
            };
            let Some(np_list) = new_cells.get(&key) else {
                continue;
            };
            let shared_p = op_list.len().min(np_list.len());
            for k in 0..shared_p {
                let op = op_list[k];
                let np = np_list[k];
                if para_exact_eq(op, np) {
                    report.paragraphs_unchanged += 1;
                } else if para_compatible_for_inline_diff(op, np) {
                    let changed = diff_paragraph_pair(
                        old_doc_xml,
                        new_doc_xml,
                        old_idx,
                        new_idx,
                        op,
                        np,
                        patches,
                        tb,
                        report,
                    )?;
                    if changed {
                        report.paragraphs_modified += 1;
                    } else {
                        report.paragraphs_unchanged += 1;
                    }
                } else {
                    report.paragraphs_unchanged += 1;
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_inserted_paragraphs(
    new_doc_xml: &str,
    paras: &[&ParagraphSpan],
    insert_offset: usize,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    bm_remapper: &mut BookmarkRemapper,
    author: &str,
    date_iso: &str,
    report: &mut DiffReport,
) -> Result<(), ReviewError> {
    let mut combined = String::new();
    for np in paras {
        combined.push_str(&build_inserted_paragraph_xml(
            new_doc_xml,
            np,
            tb,
            bm_remapper,
            author,
            date_iso,
            &mut report.insertions,
        )?);
        report.paragraphs_inserted += 1;
    }
    patches.insert_at(insert_offset, combined);
    Ok(())
}

fn insert_before_body_end(
    doc_xml: &str,
    inserted: &str,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut body_depth = 0usize;
    let mut inner_depth = 0usize;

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
                if qn.as_ref() == "w:body" {
                    body_depth += 1;
                } else if body_depth == 1 {
                    if inner_depth == 0 && qn.as_ref() == "w:sectPr" {
                        patches.insert_at(ev_start, inserted.to_string());
                        return Ok(());
                    }
                    inner_depth += 1;
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "w:body" && body_depth == 0 {
                    let raw = &doc_xml[ev_start..ev_end];
                    let open = raw.strip_suffix("/>").unwrap_or("<w:body");
                    patches.replace(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!("{open}>{inserted}</w:body>"),
                    );
                    return Ok(());
                } else if body_depth == 1 && inner_depth == 0 && qn.as_ref() == "w:sectPr" {
                    patches.insert_at(ev_start, inserted.to_string());
                    return Ok(());
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "w:body" && body_depth == 1 {
                    patches.insert_at(ev_start, inserted.to_string());
                    return Ok(());
                } else if body_depth == 1 && inner_depth > 0 {
                    inner_depth -= 1;
                }
            }
            _ => {}
        }
    }

    Err(ReviewError::Edit(
        "could not locate <w:body> insertion point in document".to_string(),
    ))
}

fn para_exact_eq(a: &ParagraphSpan, b: &ParagraphSpan) -> bool {
    a.final_text == b.final_text
        && a.has_math == b.has_math
        && a.has_citations == b.has_citations
        && a.has_drawings == b.has_drawings
}

fn para_compatible_for_inline_diff(a: &ParagraphSpan, b: &ParagraphSpan) -> bool {
    a.has_math == b.has_math
        && a.has_citations == b.has_citations
        && a.has_drawings == b.has_drawings
}

fn hash_token_u64(tok: &str) -> u64 {
    let mut h = DefaultHasher::new();
    tok.hash(&mut h);
    h.finish()
}

fn para_hash(p: &ParagraphSpan) -> u64 {
    let mut h = DefaultHasher::new();
    p.final_text.hash(&mut h);
    let flags = (p.has_math as u8) | ((p.has_citations as u8) << 1) | ((p.has_drawings as u8) << 2);
    flags.hash(&mut h);
    h.finish()
}

struct GapTokenSig {
    total_len: usize,
    counts: Vec<(u64, u32)>,
}

impl GapTokenSig {
    fn from_text(text: &str) -> Self {
        let mut hashes: Vec<u64> = tokenize_for_diff(text)
            .into_iter()
            .filter(|t| !t.chars().all(char::is_whitespace))
            .map(hash_token_u64)
            .collect();
        let total_len = hashes.len();
        if total_len == 0 {
            return Self {
                total_len: 0,
                counts: Vec::new(),
            };
        }
        hashes.sort_unstable();
        let mut counts = Vec::with_capacity(hashes.len());
        let mut cur = hashes[0];
        let mut cnt = 1u32;
        for &h in &hashes[1..] {
            if h == cur {
                cnt += 1;
            } else {
                counts.push((cur, cnt));
                cur = h;
                cnt = 1;
            }
        }
        counts.push((cur, cnt));
        Self { total_len, counts }
    }

    fn dice_similarity(&self, other: &Self) -> f64 {
        let la = self.total_len;
        let lb = other.total_len;
        if la == 0 && lb == 0 {
            return 1.0;
        }
        if la == 0 || lb == 0 {
            return 0.0;
        }
        let (min_len, max_len) = if la <= lb { (la, lb) } else { (lb, la) };
        // Exact bound: (2 * min_len) / (la + lb) < 0.20  <==>  9 * min_len < max_len.
        if min_len.saturating_mul(9) < max_len {
            return 0.0;
        }
        let mut ia = 0usize;
        let mut ib = 0usize;
        let mut overlap = 0usize;
        while ia < self.counts.len() && ib < other.counts.len() {
            match self.counts[ia].0.cmp(&other.counts[ib].0) {
                Ordering::Less => ia += 1,
                Ordering::Greater => ib += 1,
                Ordering::Equal => {
                    overlap += self.counts[ia].1.min(other.counts[ib].1) as usize;
                    ia += 1;
                    ib += 1;
                }
            }
        }
        (2.0 * overlap as f64) / ((la + lb) as f64)
    }
}

fn align_paragraphs(old_p: &[&ParagraphSpan], new_p: &[&ParagraphSpan]) -> Vec<AlignOp> {
    let m = old_p.len();
    let n = new_p.len();

    let mut prefix = 0usize;
    while prefix < m && prefix < n && para_exact_eq(old_p[prefix], new_p[prefix]) {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (m - prefix)
        && suffix < (n - prefix)
        && para_exact_eq(old_p[m - 1 - suffix], new_p[n - 1 - suffix])
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(m.max(n));
    for k in 0..prefix {
        ops.push(AlignOp::Equal(k, k));
    }

    let mid_m = m - prefix - suffix;
    let mid_n = n - prefix - suffix;
    if mid_m > 0 || mid_n > 0 {
        let anchors = compute_exact_lcs_anchors(
            &old_p[prefix..prefix + mid_m],
            &new_p[prefix..prefix + mid_n],
        );

        let mut prev_i = 0usize;
        let mut prev_j = 0usize;
        for (ai, aj) in anchors.into_iter().chain(std::iter::once((mid_m, mid_n))) {
            if ai > prev_i || aj > prev_j {
                align_gap(
                    old_p,
                    new_p,
                    prefix + prev_i,
                    prefix + ai,
                    prefix + prev_j,
                    prefix + aj,
                    &mut ops,
                );
            }
            if ai < mid_m && aj < mid_n {
                ops.push(AlignOp::Equal(prefix + ai, prefix + aj));
            }
            prev_i = ai + 1;
            prev_j = aj + 1;
        }
    }

    for k in 0..suffix {
        ops.push(AlignOp::Equal(m - suffix + k, n - suffix + k));
    }

    ops
}

fn compute_exact_lcs_anchors(a: &[&ParagraphSpan], b: &[&ParagraphSpan]) -> Vec<(usize, usize)> {
    let m = a.len();
    let n = b.len();
    if m == 0 || n == 0 {
        return Vec::new();
    }
    let hash_a: Vec<u64> = a.iter().map(|p| para_hash(p)).collect();
    let hash_b: Vec<u64> = b.iter().map(|p| para_hash(p)).collect();
    let mut anchors = Vec::with_capacity(m.min(n));
    lcs_anchors_rec(a, b, &hash_a, &hash_b, 0, m, 0, n, 0, &mut anchors);
    anchors
}

fn patience_lis(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails_val: Vec<usize> = Vec::with_capacity(pairs.len());
    let mut tails_idx: Vec<usize> = Vec::with_capacity(pairs.len());
    let mut prev: Vec<usize> = vec![usize::MAX; pairs.len()];

    for (k, &(_, j)) in pairs.iter().enumerate() {
        let pos = tails_val.partition_point(|&v| v < j);
        if pos > 0 {
            prev[k] = tails_idx[pos - 1];
        }
        if pos == tails_val.len() {
            tails_val.push(j);
            tails_idx.push(k);
        } else {
            tails_val[pos] = j;
            tails_idx[pos] = k;
        }
    }

    let mut lis = Vec::with_capacity(tails_idx.len());
    if let Some(&last_idx) = tails_idx.last() {
        let mut cur = last_idx;
        while cur != usize::MAX {
            lis.push(pairs[cur]);
            cur = prev[cur];
        }
        lis.reverse();
    }
    lis
}

#[allow(clippy::too_many_arguments)]
fn greedy_hash_anchors(
    a: &[&ParagraphSpan],
    b: &[&ParagraphSpan],
    hash_a: &[u64],
    hash_b: &[u64],
    a_lo: usize,
    a_hi: usize,
    b_lo: usize,
    b_hi: usize,
    out: &mut Vec<(usize, usize)>,
) {
    let mut j_cur = b_lo;
    for i in a_lo..a_hi {
        if j_cur >= b_hi {
            break;
        }
        let ha = hash_a[i];
        if let Some(rel) = (j_cur..b_hi).position(|j| hash_b[j] == ha && para_exact_eq(a[i], b[j]))
        {
            let j = j_cur + rel;
            out.push((i, j));
            j_cur = j + 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn lcs_anchors_rec(
    a: &[&ParagraphSpan],
    b: &[&ParagraphSpan],
    hash_a: &[u64],
    hash_b: &[u64],
    mut a_lo: usize,
    mut a_hi: usize,
    mut b_lo: usize,
    mut b_hi: usize,
    depth: usize,
    out: &mut Vec<(usize, usize)>,
) {
    const MAX_HIST_DEPTH: usize = 128;
    const MAX_HIST_PROBES: usize = 64;

    let mut suffix_runs: Vec<(usize, usize, usize)> = Vec::new();

    while a_lo < a_hi && b_lo < b_hi {
        while a_lo < a_hi
            && b_lo < b_hi
            && hash_a[a_lo] == hash_b[b_lo]
            && para_exact_eq(a[a_lo], b[b_lo])
        {
            out.push((a_lo, b_lo));
            a_lo += 1;
            b_lo += 1;
        }

        let mut suffix_count = 0usize;
        while a_lo < a_hi
            && b_lo < b_hi
            && hash_a[a_hi - 1] == hash_b[b_hi - 1]
            && para_exact_eq(a[a_hi - 1], b[b_hi - 1])
        {
            a_hi -= 1;
            b_hi -= 1;
            suffix_count += 1;
        }
        if suffix_count > 0 {
            suffix_runs.push((a_hi, b_hi, suffix_count));
        }

        if a_lo >= a_hi || b_lo >= b_hi {
            break;
        }

        if depth >= MAX_HIST_DEPTH {
            greedy_hash_anchors(a, b, hash_a, hash_b, a_lo, a_hi, b_lo, b_hi, out);
            break;
        }

        let mut counts_a: HashMap<u64, u32> = HashMap::with_capacity(a_hi - a_lo);
        for &h in &hash_a[a_lo..a_hi] {
            *counts_a.entry(h).or_insert(0) += 1;
        }

        let mut map_b: HashMap<u64, (u32, usize, usize)> = HashMap::with_capacity(b_hi - b_lo);
        let mut next_b = vec![usize::MAX; b_hi - b_lo];
        for (rel, &h) in hash_b[b_lo..b_hi].iter().enumerate() {
            match map_b.get_mut(&h) {
                Some((cnt, _head, tail)) => {
                    *cnt += 1;
                    next_b[*tail] = rel;
                    *tail = rel;
                }
                None => {
                    map_b.insert(h, (1, rel, rel));
                }
            }
        }

        // 1. Patience LCS on unique common anchors.
        let mut unique_pairs: Vec<(usize, usize)> = Vec::new();
        for (i_rel, &h) in hash_a[a_lo..a_hi].iter().enumerate() {
            if counts_a.get(&h) == Some(&1)
                && let Some(&(1, head_j_rel, _)) = map_b.get(&h)
            {
                let i = a_lo + i_rel;
                let j = b_lo + head_j_rel;
                if para_exact_eq(a[i], b[j]) {
                    unique_pairs.push((i, j));
                }
            }
        }

        if !unique_pairs.is_empty() {
            let lis = patience_lis(&unique_pairs);
            let mut prev_a = a_lo;
            let mut prev_b = b_lo;
            for (ai, aj) in lis {
                if ai > prev_a && aj > prev_b {
                    lcs_anchors_rec(a, b, hash_a, hash_b, prev_a, ai, prev_b, aj, depth + 1, out);
                }
                out.push((ai, aj));
                prev_a = ai + 1;
                prev_b = aj + 1;
            }
            a_lo = prev_a;
            b_lo = prev_b;
            continue;
        }

        // 2. Histogram LCS fallback: expand longest contiguous run of lowest-frequency shared hash.
        let mut best_h_info: Option<(u32, u64)> = None;
        for &h in &hash_a[a_lo..a_hi] {
            if let (Some(&ca), Some(&(cb, _, _))) = (counts_a.get(&h), map_b.get(&h)) {
                let score = ca.saturating_add(cb);
                if best_h_info.is_none_or(|(bs, _)| score < bs) {
                    best_h_info = Some((score, h));
                }
            }
        }
        let Some((_, best_h)) = best_h_info else {
            break;
        };
        let Some(&(_, head_j_rel, _)) = map_b.get(&best_h) else {
            break;
        };

        let mut best_block: Option<(usize, usize, usize, usize, usize)> = None;
        let mut i_probes = 0usize;
        for i in a_lo..a_hi {
            if hash_a[i] != best_h {
                continue;
            }
            if i_probes >= MAX_HIST_PROBES {
                break;
            }
            i_probes += 1;

            let mut j_rel = head_j_rel;
            let mut j_probes = 0usize;
            while j_rel != usize::MAX && j_probes < MAX_HIST_PROBES {
                let j = b_lo + j_rel;
                j_probes += 1;
                j_rel = next_b[j_rel];

                if let Some((_, bsa, bea, bsb, beb)) = best_block
                    && i >= bsa
                    && i < bea
                    && j >= bsb
                    && j < beb
                    && (i - bsa) == (j - bsb)
                {
                    continue;
                }
                if !para_exact_eq(a[i], b[j]) {
                    continue;
                }

                let mut sa = i;
                let mut sb = j;
                while sa > a_lo
                    && sb > b_lo
                    && hash_a[sa - 1] == hash_b[sb - 1]
                    && para_exact_eq(a[sa - 1], b[sb - 1])
                {
                    sa -= 1;
                    sb -= 1;
                }
                let mut ea = i + 1;
                let mut eb = j + 1;
                while ea < a_hi
                    && eb < b_hi
                    && hash_a[ea] == hash_b[eb]
                    && para_exact_eq(a[ea], b[eb])
                {
                    ea += 1;
                    eb += 1;
                }
                let run_len = ea - sa;
                if best_block.is_none_or(|(blen, _, _, _, _)| run_len > blen) {
                    best_block = Some((run_len, sa, ea, sb, eb));
                }
            }
        }

        let Some((_, sa, ea, sb, eb)) = best_block else {
            break;
        };
        if sa > a_lo && sb > b_lo {
            lcs_anchors_rec(a, b, hash_a, hash_b, a_lo, sa, b_lo, sb, depth + 1, out);
        }
        for k in 0..(ea - sa) {
            out.push((sa + k, sb + k));
        }
        a_lo = ea;
        b_lo = eb;
    }

    for &(sa_end, sb_end, sc) in suffix_runs.iter().rev() {
        for k in 0..sc {
            out.push((sa_end + k, sb_end + k));
        }
    }
}

fn align_gap(
    old_p: &[&ParagraphSpan],
    new_p: &[&ParagraphSpan],
    o_start: usize,
    o_end: usize,
    n_start: usize,
    n_end: usize,
    ops: &mut Vec<AlignOp>,
) {
    let r = o_end - o_start;
    let c = n_end - n_start;
    if r == 0 {
        for j in n_start..n_end {
            ops.push(AlignOp::Insert(j));
        }
        return;
    }
    if c == 0 {
        for i in o_start..o_end {
            ops.push(AlignOp::Delete(i));
        }
        return;
    }
    if r == 1 && c == 1 {
        let a = old_p[o_start];
        let b = new_p[n_start];
        if para_compatible_for_inline_diff(a, b)
            && !a.final_text.trim().is_empty()
            && !b.final_text.trim().is_empty()
        {
            ops.push(AlignOp::Modify(o_start, n_start));
        } else {
            ops.push(AlignOp::Delete(o_start));
            ops.push(AlignOp::Insert(n_start));
        }
        return;
    }

    if r.saturating_mul(c) > 100_000 {
        for i in o_start..o_end {
            ops.push(AlignOp::Delete(i));
        }
        for j in n_start..n_end {
            ops.push(AlignOp::Insert(j));
        }
        return;
    }

    // Pre-tokenize each gap paragraph ONCE in O(r + c).
    let old_sigs: Vec<GapTokenSig> = (o_start..o_end)
        .map(|idx| GapTokenSig::from_text(&old_p[idx].final_text))
        .collect();
    let new_sigs: Vec<GapTokenSig> = (n_start..n_end)
        .map(|idx| GapTokenSig::from_text(&new_p[idx].final_text))
        .collect();

    // Weighted monotonic DP pairing similar paragraphs in the gap.
    let cols = c + 1;
    let mut dp = vec![0.0f64; (r + 1) * cols];
    let mut sim_cache = vec![-1.0f64; r * c];

    for i in 0..r {
        for j in 0..c {
            let a = old_p[o_start + i];
            let b = new_p[n_start + j];
            if para_compatible_for_inline_diff(a, b) {
                let s = old_sigs[i].dice_similarity(&new_sigs[j]);
                if s >= 0.20 {
                    sim_cache[i * c + j] = s;
                }
            }
        }
    }

    for i in (0..r).rev() {
        for j in (0..c).rev() {
            let skip_old = dp[(i + 1) * cols + j];
            let skip_new = dp[i * cols + (j + 1)];
            let mut best = skip_old.max(skip_new);
            let s = sim_cache[i * c + j];
            if s >= 0.0 {
                let pair_score = s + dp[(i + 1) * cols + (j + 1)];
                if pair_score > best {
                    best = pair_score;
                }
            }
            dp[i * cols + j] = best;
        }
    }

    let mut i = 0usize;
    let mut j = 0usize;
    while i < r && j < c {
        let s = sim_cache[i * c + j];
        let cur = dp[i * cols + j];
        if s >= 0.0 && (s + dp[(i + 1) * cols + (j + 1)] - cur).abs() < 1e-9 {
            ops.push(AlignOp::Modify(o_start + i, n_start + j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            ops.push(AlignOp::Delete(o_start + i));
            i += 1;
        } else {
            ops.push(AlignOp::Insert(n_start + j));
            j += 1;
        }
    }
    while i < r {
        ops.push(AlignOp::Delete(o_start + i));
        i += 1;
    }
    while j < c {
        ops.push(AlignOp::Insert(n_start + j));
        j += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_paragraph_pair(
    old_doc_xml: &str,
    new_doc_xml: &str,
    old_idx: &DocumentIndex,
    new_idx: &DocumentIndex,
    old_p: &ParagraphSpan,
    new_p: &ParagraphSpan,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    report: &mut DiffReport,
) -> Result<bool, ReviewError> {
    let old_clusters = extract_editable_clusters_with_context(
        old_doc_xml,
        old_p.span,
        false,
        old_idx.incoming_complex_fields(old_p.span.start),
    )?;
    let new_clusters = extract_editable_clusters_with_context(
        new_doc_xml,
        new_p.span,
        false,
        new_idx.incoming_complex_fields(new_p.span.start),
    )?;

    if old_clusters.is_empty() && new_clusters.is_empty() {
        return Ok(false);
    }

    let mut changed = false;

    if old_clusters.len() == new_clusters.len() {
        for (oc, nc) in old_clusters.iter().zip(new_clusters.iter()) {
            if oc.combined_text != nc.combined_text {
                patch_cluster_diff(
                    old_doc_xml,
                    oc,
                    Some(nc),
                    &nc.combined_text,
                    patches,
                    tb,
                    report,
                )?;
                changed = true;
            }
        }
        return Ok(changed);
    }

    // Different number of clusters (e.g., text added after a math/citation barrier,
    // or empty old paragraph receiving text). Align clusters conservatively.
    if old_clusters.is_empty() {
        let mut ins_runs = String::new();
        for nc in &new_clusters {
            for r in &nc.runs {
                ins_runs.push_str(&build_run_with_rpr(r.rpr_xml.as_deref(), &r.text, false));
            }
        }
        if !ins_runs.is_empty() {
            let ins_xml = tb.wrap_insertion(&ins_runs)?;
            report.insertions += 1;
            insert_into_paragraph_end(old_doc_xml, old_p.span, &ins_xml, patches)?;
            return Ok(true);
        }
        return Ok(false);
    }

    if new_clusters.is_empty() {
        for oc in &old_clusters {
            mark_cluster_deleted(oc, patches, tb, report)?;
            changed = true;
        }
        return Ok(changed);
    }

    // Pair leading clusters 1-to-1 up to min length, handle remainder cleanly.
    let shared = old_clusters.len().min(new_clusters.len());
    for idx in 0..shared {
        let oc = &old_clusters[idx];
        let nc = &new_clusters[idx];
        if oc.combined_text != nc.combined_text {
            patch_cluster_diff(
                old_doc_xml,
                oc,
                Some(nc),
                &nc.combined_text,
                patches,
                tb,
                report,
            )?;
            changed = true;
        }
    }
    for oc in &old_clusters[shared..] {
        mark_cluster_deleted(oc, patches, tb, report)?;
        changed = true;
    }
    if new_clusters.len() > shared {
        let mut extra_runs = String::new();
        let fallback_rpr = old_clusters
            .last()
            .and_then(|c| c.runs.last())
            .and_then(|r| r.rpr_xml.as_deref());
        for nc in &new_clusters[shared..] {
            for r in &nc.runs {
                extra_runs.push_str(&build_run_with_rpr(
                    r.rpr_xml.as_deref().or(fallback_rpr),
                    &r.text,
                    false,
                ));
            }
        }
        if !extra_runs.is_empty() {
            let ins_xml = tb.wrap_insertion(&extra_runs)?;
            report.insertions += 1;
            insert_into_paragraph_end(old_doc_xml, old_p.span, &ins_xml, patches)?;
            changed = true;
        }
    }

    Ok(changed)
}

fn insert_into_paragraph_end(
    doc_xml: &str,
    para_span: ByteSpan,
    xml_to_insert: &str,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    let slice = para_span.slice(doc_xml);
    if let Some(stripped) = slice.strip_suffix("/>") {
        patches.replace(para_span, format!("{stripped}>{xml_to_insert}</w:p>"));
        return Ok(());
    }
    if let Some(close_rel) = slice.rfind("</w:p>") {
        patches.insert_at(para_span.start + close_rel, xml_to_insert.to_string());
        return Ok(());
    }
    Err(ReviewError::Edit(
        "malformed <w:p> paragraph end when inserting diff runs".to_string(),
    ))
}

fn mark_cluster_deleted(
    cluster: &EditableCluster,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    report: &mut DiffReport,
) -> Result<(), ReviewError> {
    if crate::track::patch_cluster_deletion(cluster, patches, tb)? {
        report.deletions += 1;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn mark_paragraph_deleted(
    old_doc_xml: &str,
    old_idx: &DocumentIndex,
    old_p: &ParagraphSpan,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    author: &str,
    date_iso: &str,
    report: &mut DiffReport,
) -> Result<(), ReviewError> {
    let tpl = extract_para_style_template(old_p.span.slice(old_doc_xml));
    let p_del_id = tb.alloc_id();
    let new_ppr = inject_ppr_revision_marker(&tpl.p_pr_xml, "del", p_del_id, author, date_iso);
    report.deletions += 1;

    let slice = old_p.span.slice(old_doc_xml);
    if let Some(stripped) = slice.strip_suffix("/>") {
        patches.replace(old_p.span, format!("{stripped}>{new_ppr}</w:p>"));
        return Ok(());
    }

    let p_open_end = old_p.span.start + slice.find('>').map(|i| i + 1).unwrap_or(5);
    if let Some(ppr_end) = old_p.p_pr_end {
        patches.replace(
            ByteSpan {
                start: p_open_end,
                end: ppr_end,
            },
            new_ppr,
        );
    } else {
        patches.insert_at(p_open_end, new_ppr);
    }

    // Wrap editable clusters in <w:del>, leaving <m:oMath>, drawings, and fields outside <w:del>.
    let clusters = extract_editable_clusters_with_context(
        old_doc_xml,
        old_p.span,
        false,
        old_idx.incoming_complex_fields(old_p.span.start),
    )?;
    for cluster in &clusters {
        mark_cluster_deleted(cluster, patches, tb, report)?;
    }

    Ok(())
}

fn patch_cluster_diff(
    old_doc_xml: &str,
    old_cluster: &EditableCluster,
    new_cluster: Option<&EditableCluster>,
    new_text: &str,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    report: &mut DiffReport,
) -> Result<(), ReviewError> {
    if old_cluster.runs.is_empty() {
        return Ok(());
    }

    let old_text = &old_cluster.combined_text;
    let diff_ops = compute_word_diff(old_text, new_text);
    if !diff_ops
        .iter()
        .any(|op| !matches!(op, DiffSpan::Equal { .. }))
    {
        return Ok(());
    }

    let old_offsets = compute_run_offsets(&old_cluster.runs);
    let new_offsets = new_cluster.map(|nc| compute_run_offsets(&nc.runs));
    let fallback_rpr = old_cluster.runs.first().and_then(|r| r.rpr_xml.as_deref());

    let mut rebuilt = String::new();
    let ins_wrapper = &old_cluster.ins_wrapper;
    let mut in_open_existing_ins = false;

    for (idx, op) in diff_ops.iter().enumerate() {
        match *op {
            DiffSpan::Equal {
                old_start, old_end, ..
            } => {
                let eq_xml = emit_runs_for_range(
                    old_doc_xml,
                    &old_cluster.runs,
                    &old_offsets,
                    old_start,
                    old_end,
                    false,
                    None,
                );
                if let Some(ins) = ins_wrapper {
                    if idx == 0 && old_start == 0 {
                        // Starts cleanly inside the existing <w:ins> open tag if we replace runs only.
                        in_open_existing_ins = true;
                    } else if !in_open_existing_ins {
                        let reopened =
                            crate::track::reopen_ins_tag_with_id(&ins.open_tag, tb.alloc_id());
                        rebuilt.push_str(&reopened);
                        in_open_existing_ins = true;
                    }
                }
                rebuilt.push_str(&eq_xml);
            }
            DiffSpan::Delete { old_start, old_end } => {
                if ins_wrapper.is_some() && in_open_existing_ins {
                    rebuilt.push_str("</w:ins>");
                    in_open_existing_ins = false;
                }
                let del_runs = emit_runs_for_range(
                    old_doc_xml,
                    &old_cluster.runs,
                    &old_offsets,
                    old_start,
                    old_end,
                    true,
                    None,
                );
                if !del_runs.is_empty() {
                    rebuilt.push_str(&tb.wrap_deletion(&del_runs)?);
                    report.deletions += 1;
                }
            }
            DiffSpan::Insert { new_start, new_end } => {
                if ins_wrapper.is_some() && in_open_existing_ins {
                    rebuilt.push_str("</w:ins>");
                    in_open_existing_ins = false;
                }
                let ins_runs = match (new_cluster, new_offsets.as_ref()) {
                    (Some(nc), Some(noffs)) => emit_runs_for_range(
                        "",
                        &nc.runs,
                        noffs,
                        new_start,
                        new_end,
                        false,
                        fallback_rpr,
                    ),
                    _ => build_run_with_rpr(fallback_rpr, &new_text[new_start..new_end], false),
                };
                if !ins_runs.is_empty() {
                    rebuilt.push_str(&tb.wrap_insertion(&ins_runs)?);
                    report.insertions += 1;
                }
            }
        }
    }

    let (Some(first_run), Some(last_run)) = (old_cluster.runs.first(), old_cluster.runs.last())
    else {
        return Ok(());
    };

    if let Some(ins) = ins_wrapper {
        let at_start = first_run.run_span.start == ins.ins_span.start + ins.open_tag.len();
        let at_end = last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end;
        let patch_start = if at_start {
            ins.ins_span.start
        } else {
            first_run.run_span.start
        };
        let patch_end = if at_end {
            ins.ins_span.end
        } else {
            last_run.run_span.end
        };

        let mut final_xml = String::new();
        let starts_with_equal = matches!(diff_ops.first(), Some(DiffSpan::Equal { .. }));
        if at_start && starts_with_equal {
            final_xml.push_str(&ins.open_tag);
        } else if !at_start && !starts_with_equal {
            final_xml.push_str("</w:ins>");
        } else if !at_start && starts_with_equal {
            // Equal runs stay inside the existing open <w:ins> that precedes first_run.
        }
        final_xml.push_str(&rebuilt);
        if at_end && in_open_existing_ins {
            final_xml.push_str("</w:ins>");
        } else if !at_end && !in_open_existing_ins {
            let reopened = crate::track::reopen_ins_tag_with_id(&ins.open_tag, tb.alloc_id());
            final_xml.push_str(&reopened);
        }
        patches.replace(
            ByteSpan {
                start: patch_start,
                end: patch_end,
            },
            final_xml,
        );
    } else {
        patches.replace(
            ByteSpan {
                start: first_run.run_span.start,
                end: last_run.run_span.end,
            },
            rebuilt,
        );
    }

    Ok(())
}

fn compute_run_offsets(runs: &[EditableRun]) -> Vec<(usize, usize)> {
    let mut offsets = Vec::with_capacity(runs.len());
    let mut acc = 0usize;
    for r in runs {
        let next = acc + r.text.len();
        offsets.push((acc, next));
        acc = next;
    }
    offsets
}

fn emit_runs_for_range(
    raw_doc_xml: &str,
    runs: &[EditableRun],
    offsets: &[(usize, usize)],
    start: usize,
    end: usize,
    is_del: bool,
    fallback_rpr: Option<&str>,
) -> String {
    let mut out = String::new();
    if start >= end {
        return out;
    }
    for (idx, r) in runs.iter().enumerate() {
        let (rs, re) = offsets[idx];
        if re <= start || rs >= end {
            continue;
        }
        let slice_s = start.saturating_sub(rs);
        let slice_e = end.min(re) - rs;
        if slice_s >= slice_e {
            continue;
        }
        if !is_del
            && !raw_doc_xml.is_empty()
            && slice_s == 0
            && slice_e == r.text.len()
            && r.run_span.end <= raw_doc_xml.len()
        {
            out.push_str(r.run_span.slice(raw_doc_xml));
        } else {
            let rpr = r.rpr_xml.as_deref().or(fallback_rpr);
            out.push_str(&build_run_with_rpr(rpr, &r.text[slice_s..slice_e], is_del));
        }
    }
    out
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
    )
}

/// Tokenizes `text` into contiguous byte-offset tokens: whitespace runs,
/// individual CJK characters, non-CJK alphanumeric/underscore word runs,
/// and individual punctuation characters.
pub(crate) fn tokenize_for_diff(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        if ch.is_whitespace() {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if next_ch.is_whitespace() {
                    end = next_idx + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push(&text[start..end]);
        } else if is_cjk_char(ch) {
            tokens.push(&text[start..start + ch.len_utf8()]);
        } else if ch.is_alphanumeric() || ch == '_' {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if (next_ch.is_alphanumeric() || next_ch == '_') && !is_cjk_char(next_ch) {
                    end = next_idx + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push(&text[start..end]);
        } else {
            tokens.push(&text[start..start + ch.len_utf8()]);
        }
    }
    tokens
}

pub(crate) fn token_offsets<'a>(base: &'a str, tokens: &[&'a str]) -> Vec<(usize, usize)> {
    let base_ptr = base.as_ptr() as usize;
    tokens
        .iter()
        .map(|t| {
            let s = (t.as_ptr() as usize) - base_ptr;
            (s, s + t.len())
        })
        .collect()
}

pub(crate) fn compute_word_diff(old_text: &str, new_text: &str) -> Vec<DiffSpan> {
    if old_text == new_text {
        return if old_text.is_empty() {
            Vec::new()
        } else {
            vec![DiffSpan::Equal {
                old_start: 0,
                old_end: old_text.len(),
                new_start: 0,
                new_end: new_text.len(),
            }]
        };
    }

    let old_toks = tokenize_for_diff(old_text);
    let new_toks = tokenize_for_diff(new_text);
    let old_offs = token_offsets(old_text, &old_toks);
    let new_offs = token_offsets(new_text, &new_toks);

    let tok_spans = diff_token_slices(
        &old_toks,
        &new_toks,
        |a, b| a == b,
        |slice| slice.iter().all(|t| t.chars().all(char::is_whitespace)),
    );

    tok_spans
        .into_iter()
        .map(|sp| match sp {
            DiffSpan::Equal {
                old_start,
                old_end,
                new_start,
                new_end,
            } => DiffSpan::Equal {
                old_start: old_offs[old_start].0,
                old_end: old_offs[old_end - 1].1,
                new_start: new_offs[new_start].0,
                new_end: new_offs[new_end - 1].1,
            },
            DiffSpan::Delete { old_start, old_end } => DiffSpan::Delete {
                old_start: old_offs[old_start].0,
                old_end: old_offs[old_end - 1].1,
            },
            DiffSpan::Insert { new_start, new_end } => DiffSpan::Insert {
                new_start: new_offs[new_start].0,
                new_end: new_offs[new_end - 1].1,
            },
        })
        .collect()
}

pub(crate) fn diff_token_slices<A, B, F, W>(
    old_toks: &[A],
    new_toks: &[B],
    eq: F,
    is_old_whitespace: W,
) -> Vec<DiffSpan>
where
    F: Fn(&A, &B) -> bool + Copy,
    W: Fn(&[A]) -> bool,
{
    let m = old_toks.len();
    let n = new_toks.len();

    let mut prefix = 0usize;
    while prefix < m && prefix < n && eq(&old_toks[prefix], &new_toks[prefix]) {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (m - prefix)
        && suffix < (n - prefix)
        && eq(&old_toks[m - 1 - suffix], &new_toks[n - 1 - suffix])
    {
        suffix += 1;
    }

    let mut raw: Vec<DiffSpan> = Vec::new();
    if prefix > 0 {
        raw.push(DiffSpan::Equal {
            old_start: 0,
            old_end: prefix,
            new_start: 0,
            new_end: prefix,
        });
    }

    let mid_m = m - prefix - suffix;
    let mid_n = n - prefix - suffix;

    if mid_m == 0 && mid_n > 0 {
        raw.push(DiffSpan::Insert {
            new_start: prefix,
            new_end: prefix + mid_n,
        });
    } else if mid_n == 0 && mid_m > 0 {
        raw.push(DiffSpan::Delete {
            old_start: prefix,
            old_end: prefix + mid_m,
        });
    } else if mid_m > 0 && mid_n > 0 {
        let mut vf = Vec::new();
        let mut vb = Vec::new();
        myers_diff_rec(
            old_toks,
            new_toks,
            eq,
            prefix,
            prefix + mid_m,
            prefix,
            prefix + mid_n,
            &mut vf,
            &mut vb,
            &mut raw,
        );
    }

    if suffix > 0 {
        raw.push(DiffSpan::Equal {
            old_start: m - suffix,
            old_end: m,
            new_start: n - suffix,
            new_end: n,
        });
    }

    coalesce_token_spans(old_toks, raw, is_old_whitespace)
}

#[allow(clippy::too_many_arguments)]
fn myers_diff_rec<A, B, F>(
    old_toks: &[A],
    new_toks: &[B],
    eq: F,
    mut a_start: usize,
    mut a_end: usize,
    mut b_start: usize,
    mut b_end: usize,
    vf: &mut Vec<isize>,
    vb: &mut Vec<isize>,
    out: &mut Vec<DiffSpan>,
) where
    F: Fn(&A, &B) -> bool + Copy,
{
    let pre_a = a_start;
    let pre_b = b_start;
    while a_start < a_end && b_start < b_end && eq(&old_toks[a_start], &new_toks[b_start]) {
        a_start += 1;
        b_start += 1;
    }
    if a_start > pre_a {
        out.push(DiffSpan::Equal {
            old_start: pre_a,
            old_end: a_start,
            new_start: pre_b,
            new_end: b_start,
        });
    }

    let post_a_end = a_end;
    let post_b_end = b_end;
    while a_start < a_end && b_start < b_end && eq(&old_toks[a_end - 1], &new_toks[b_end - 1]) {
        a_end -= 1;
        b_end -= 1;
    }

    let n = a_end - a_start;
    let m = b_end - b_start;

    if n == 0 && m == 0 {
        // Only suffix remains (emitted below).
    } else if n == 0 {
        out.push(DiffSpan::Insert {
            new_start: b_start,
            new_end: b_end,
        });
    } else if m == 0 {
        out.push(DiffSpan::Delete {
            old_start: a_start,
            old_end: a_end,
        });
    } else if n == 1 {
        let target = &old_toks[a_start];
        if let Some(rel) = new_toks[b_start..b_end].iter().position(|t| eq(target, t)) {
            if rel > 0 {
                out.push(DiffSpan::Insert {
                    new_start: b_start,
                    new_end: b_start + rel,
                });
            }
            out.push(DiffSpan::Equal {
                old_start: a_start,
                old_end: a_start + 1,
                new_start: b_start + rel,
                new_end: b_start + rel + 1,
            });
            if b_start + rel + 1 < b_end {
                out.push(DiffSpan::Insert {
                    new_start: b_start + rel + 1,
                    new_end: b_end,
                });
            }
        } else {
            out.push(DiffSpan::Delete {
                old_start: a_start,
                old_end: a_start + 1,
            });
            out.push(DiffSpan::Insert {
                new_start: b_start,
                new_end: b_end,
            });
        }
    } else if m == 1 {
        let target = &new_toks[b_start];
        if let Some(rel) = old_toks[a_start..a_end].iter().position(|t| eq(t, target)) {
            if rel > 0 {
                out.push(DiffSpan::Delete {
                    old_start: a_start,
                    old_end: a_start + rel,
                });
            }
            out.push(DiffSpan::Equal {
                old_start: a_start + rel,
                old_end: a_start + rel + 1,
                new_start: b_start,
                new_end: b_start + 1,
            });
            if a_start + rel + 1 < a_end {
                out.push(DiffSpan::Delete {
                    old_start: a_start + rel + 1,
                    old_end: a_end,
                });
            }
        } else {
            out.push(DiffSpan::Delete {
                old_start: a_start,
                old_end: a_end,
            });
            out.push(DiffSpan::Insert {
                new_start: b_start,
                new_end: b_start + 1,
            });
        }
    } else {
        let (u, v, x, y) = find_middle_snake(
            &old_toks[a_start..a_end],
            &new_toks[b_start..b_end],
            eq,
            vf,
            vb,
        );
        if u > 0 || v > 0 {
            myers_diff_rec(
                old_toks,
                new_toks,
                eq,
                a_start,
                a_start + u,
                b_start,
                b_start + v,
                vf,
                vb,
                out,
            );
        }
        if x > u {
            out.push(DiffSpan::Equal {
                old_start: a_start + u,
                old_end: a_start + x,
                new_start: b_start + v,
                new_end: b_start + y,
            });
        }
        if x < n || y < m {
            myers_diff_rec(
                old_toks,
                new_toks,
                eq,
                a_start + x,
                a_end,
                b_start + y,
                b_end,
                vf,
                vb,
                out,
            );
        }
    }

    if a_end < post_a_end {
        out.push(DiffSpan::Equal {
            old_start: a_end,
            old_end: post_a_end,
            new_start: b_end,
            new_end: post_b_end,
        });
    }
}

fn find_middle_snake<A, B, F>(
    a: &[A],
    b: &[B],
    eq: F,
    vf: &mut Vec<isize>,
    vb: &mut Vec<isize>,
) -> (usize, usize, usize, usize)
where
    F: Fn(&A, &B) -> bool,
{
    const NEG_INF: isize = isize::MIN / 4;
    const POS_INF: isize = isize::MAX / 4;

    let n = a.len();
    let m = b.len();
    let n_i = n as isize;
    let m_i = m as isize;
    let max_d = (n + m).div_ceil(2);
    let max_d_i = max_d as isize;
    let offset_i = max_d_i;
    let vec_len = 2 * max_d + 1;

    vf.resize(vec_len, NEG_INF);
    vf.fill(NEG_INF);
    vb.resize(vec_len, POS_INF);
    vb.fill(POS_INF);

    let delta = n_i - m_i;
    let odd = (delta & 1) != 0;

    let mut fx = 0isize;
    while fx < n_i && fx < m_i && eq(&a[fx as usize], &b[fx as usize]) {
        fx += 1;
    }
    vf[offset_i as usize] = fx;

    let mut bx = n_i;
    let mut by = m_i;
    while bx > 0 && by > 0 && eq(&a[(bx - 1) as usize], &b[(by - 1) as usize]) {
        bx -= 1;
        by -= 1;
    }
    vb[offset_i as usize] = bx;

    if !odd && delta == 0 && fx >= bx {
        return (0, 0, n, m);
    }

    for d in 1..=max_d_i {
        let mut k = -d;
        while k <= d {
            let x_down = if k < d {
                let px = vf[(offset_i + k + 1) as usize];
                if px >= 0 && px <= n_i && (px - k) >= 0 && (px - k) <= m_i {
                    px
                } else {
                    NEG_INF
                }
            } else {
                NEG_INF
            };
            let x_right = if k > -d {
                let px = vf[(offset_i + k - 1) as usize];
                if px >= 0 && px < n_i && (px + 1 - k) >= 0 && (px + 1 - k) <= m_i {
                    px + 1
                } else {
                    NEG_INF
                }
            } else {
                NEG_INF
            };

            let x0 = x_down.max(x_right);
            if x0 < 0 {
                vf[(offset_i + k) as usize] = NEG_INF;
                k += 2;
                continue;
            }
            let y0 = x0 - k;
            let mut x = x0;
            let mut y = y0;
            while x < n_i && y < m_i && eq(&a[x as usize], &b[y as usize]) {
                x += 1;
                y += 1;
            }
            vf[(offset_i + k) as usize] = x;

            if odd {
                let c = k - delta;
                if c >= -(d - 1) && c <= d - 1 {
                    let b_x = vb[(offset_i + c) as usize];
                    if b_x <= n_i && x >= b_x {
                        return (x0 as usize, y0 as usize, x as usize, y as usize);
                    }
                }
            }
            k += 2;
        }

        let mut c = -d;
        while c <= d {
            let k = delta + c;
            let x_up = if c > -d {
                let px = vb[(offset_i + c - 1) as usize];
                if px >= 0 && px <= n_i && (px - k) >= 0 && (px - k) <= m_i {
                    px
                } else {
                    POS_INF
                }
            } else {
                POS_INF
            };
            let x_left = if c < d {
                let px = vb[(offset_i + c + 1) as usize];
                if px > 0 && px <= n_i && (px - 1 - k) >= 0 && (px - 1 - k) <= m_i {
                    px - 1
                } else {
                    POS_INF
                }
            } else {
                POS_INF
            };

            let x_end = x_up.min(x_left);
            if x_end > n_i {
                vb[(offset_i + c) as usize] = POS_INF;
                c += 2;
                continue;
            }
            let y_end = x_end - k;
            let mut x = x_end;
            let mut y = y_end;
            while x > 0 && y > 0 && eq(&a[(x - 1) as usize], &b[(y - 1) as usize]) {
                x -= 1;
                y -= 1;
            }
            vb[(offset_i + c) as usize] = x;

            if !odd && k >= -d && k <= d {
                let f_x = vf[(offset_i + k) as usize];
                if f_x >= 0 && f_x >= x {
                    return (x as usize, y as usize, x_end as usize, y_end as usize);
                }
            }
            c += 2;
        }
    }

    (n / 2, m / 2, n / 2, m / 2)
}

fn coalesce_token_spans<A, W>(
    old_toks: &[A],
    raw: Vec<DiffSpan>,
    is_old_whitespace: W,
) -> Vec<DiffSpan>
where
    W: Fn(&[A]) -> bool,
{
    // 1. Merge adjacent same-kind spans first.
    let mut merged = merge_adjacent(raw);

    // 2. Absorb pure-whitespace Equal spans sandwiched between edits on both sides
    //    so multi-word replacements become clean single Delete + Insert pairs.
    let mut expanded: Vec<DiffSpan> = Vec::with_capacity(merged.len());
    for i in 0..merged.len() {
        let prev_is_edit = i > 0 && !matches!(merged[i - 1], DiffSpan::Equal { .. });
        let next_is_edit = i + 1 < merged.len() && !matches!(merged[i + 1], DiffSpan::Equal { .. });
        if prev_is_edit
            && next_is_edit
            && let DiffSpan::Equal {
                old_start,
                old_end,
                new_start,
                new_end,
            } = merged[i]
            && is_old_whitespace(&old_toks[old_start..old_end])
        {
            expanded.push(DiffSpan::Delete { old_start, old_end });
            expanded.push(DiffSpan::Insert { new_start, new_end });
            continue;
        }
        expanded.push(merged[i].clone());
    }
    merged = merge_adjacent(expanded);

    // 3. Within any contiguous edit block (sequence of Deletes and Inserts), group all
    //    Deletes before all Inserts so Word renders "old -> new" cleanly.
    let mut ordered: Vec<DiffSpan> = Vec::with_capacity(merged.len());
    let mut k = 0usize;
    while k < merged.len() {
        if matches!(merged[k], DiffSpan::Equal { .. }) {
            ordered.push(merged[k].clone());
            k += 1;
            continue;
        }
        let mut del_range: Option<(usize, usize)> = None;
        let mut ins_range: Option<(usize, usize)> = None;
        while k < merged.len() && !matches!(merged[k], DiffSpan::Equal { .. }) {
            match merged[k] {
                DiffSpan::Delete { old_start, old_end } => {
                    del_range = Some(match del_range {
                        Some((s, _)) => (s, old_end),
                        None => (old_start, old_end),
                    });
                }
                DiffSpan::Insert { new_start, new_end } => {
                    ins_range = Some(match ins_range {
                        Some((s, _)) => (s, new_end),
                        None => (new_start, new_end),
                    });
                }
                DiffSpan::Equal { .. } => unreachable!(),
            }
            k += 1;
        }
        if let Some((old_start, old_end)) = del_range {
            ordered.push(DiffSpan::Delete { old_start, old_end });
        }
        if let Some((new_start, new_end)) = ins_range {
            ordered.push(DiffSpan::Insert { new_start, new_end });
        }
    }
    ordered
}

fn merge_adjacent(spans: Vec<DiffSpan>) -> Vec<DiffSpan> {
    let mut out: Vec<DiffSpan> = Vec::with_capacity(spans.len());
    for sp in spans {
        match (out.last_mut(), &sp) {
            (
                Some(DiffSpan::Equal {
                    old_end: oe,
                    new_end: ne,
                    ..
                }),
                DiffSpan::Equal {
                    old_start: os,
                    old_end: o2,
                    new_start: ns,
                    new_end: n2,
                },
            ) if *oe == *os && *ne == *ns => {
                *oe = *o2;
                *ne = *n2;
            }
            (
                Some(DiffSpan::Delete { old_end: oe, .. }),
                DiffSpan::Delete {
                    old_start: os,
                    old_end: o2,
                },
            ) if *oe == *os => {
                *oe = *o2;
            }
            (
                Some(DiffSpan::Insert { new_end: ne, .. }),
                DiffSpan::Insert {
                    new_start: ns,
                    new_end: n2,
                },
            ) if *ne == *ns => {
                *ne = *n2;
            }
            _ => out.push(sp),
        }
    }
    out
}

struct BookmarkRemapper {
    used_ids: HashSet<String>,
    next_id: i64,
}

impl BookmarkRemapper {
    fn from_index(index: &DocumentIndex) -> Self {
        let mut used_ids = HashSet::with_capacity(index.bookmarks.len());
        let mut max_id = -1i64;
        for bm in &index.bookmarks {
            used_ids.insert(bm.id.clone());
            if let Ok(n) = bm.id.trim().parse::<i64>() {
                max_id = max_id.max(n);
            }
        }
        Self {
            used_ids,
            next_id: max_id.saturating_add(1).max(0),
        }
    }

    fn alloc_id(&mut self) -> String {
        loop {
            let candidate = self.next_id.to_string();
            self.next_id = self.next_id.saturating_add(1);
            if self.used_ids.insert(candidate.clone()) {
                return candidate;
            }
        }
    }
}

fn rewrite_bookmark_id_attr(tag: &str, new_id: &str) -> String {
    for attr in crate::sanitize::scan_tag_attributes(tag) {
        if attr.name == "w:id" {
            return format!(
                "{}{}{}",
                &tag[..attr.val_start],
                wordx_span::escape_xml_attr(new_id),
                &tag[attr.val_end..]
            );
        }
    }
    tag.to_string()
}

struct BookmarkSlot {
    body_offset: usize,
    is_start: bool,
    id: Option<String>,
    tag_xml: String,
    close_tag: Option<&'static str>,
}

fn splice_remapped_bookmarks(
    body: String,
    slots: &[BookmarkSlot],
    bm_remapper: &mut BookmarkRemapper,
) -> String {
    let mut start_counts: HashMap<&str, usize> = HashMap::new();
    let mut end_counts: HashMap<&str, usize> = HashMap::new();
    let mut open_starts: Vec<&str> = Vec::new();
    let mut matched: HashSet<&str> = HashSet::new();

    for slot in slots {
        let Some(ref id) = slot.id else {
            continue;
        };
        if slot.is_start {
            *start_counts.entry(id.as_str()).or_insert(0) += 1;
            open_starts.push(id.as_str());
        } else {
            *end_counts.entry(id.as_str()).or_insert(0) += 1;
            if let Some(pos) = open_starts.iter().rposition(|s| *s == id.as_str()) {
                open_starts.remove(pos);
                matched.insert(id.as_str());
            }
        }
    }
    matched.retain(|id| start_counts.get(id) == Some(&1) && end_counts.get(id) == Some(&1));

    let mut para_bm_map: HashMap<String, String> = HashMap::with_capacity(matched.len());
    let mut out = String::with_capacity(body.len());
    let mut cursor = 0usize;
    for slot in slots {
        out.push_str(&body[cursor..slot.body_offset]);
        cursor = slot.body_offset;
        if let Some(orig_id) = slot.id.as_deref()
            && matched.contains(orig_id)
        {
            let new_id = para_bm_map
                .entry(orig_id.to_string())
                .or_insert_with(|| bm_remapper.alloc_id());
            out.push_str(&rewrite_bookmark_id_attr(&slot.tag_xml, new_id));
            if let Some(close_tag) = slot.close_tag {
                out.push_str(close_tag);
            }
        }
    }
    out.push_str(&body[cursor..]);
    out
}

/// Builds a `<w:p>` for an inserted paragraph from `new_doc_xml`, wrapping normal runs
/// in `<w:ins>` and marking `<w:pPr><w:rPr><w:ins .../></w:rPr></w:pPr>`, while keeping
/// `<m:oMath>`, `<w:drawing>`, `<w:sdt>`, and `<w:fldChar>` citation fields strictly outside `<w:ins>`.
fn build_inserted_paragraph_xml(
    new_doc_xml: &str,
    new_p: &ParagraphSpan,
    tb: &mut TrackChangeBuilder,
    bm_remapper: &mut BookmarkRemapper,
    author: &str,
    date_iso: &str,
    insertions: &mut usize,
) -> Result<String, ReviewError> {
    let para_xml = new_p.span.slice(new_doc_xml);
    let tpl = extract_cloned_para_style_template(para_xml);
    let p_ins_id = tb.alloc_id();
    let new_ppr = inject_ppr_revision_marker(&tpl.p_pr_xml, "ins", p_ins_id, author, date_iso);
    *insertions += 1;

    let mut body = String::new();
    let mut buffered_runs = String::new();

    let flush_buf = |buf: &mut String,
                     out: &mut String,
                     tb: &mut TrackChangeBuilder,
                     ins_cnt: &mut usize|
     -> Result<(), ReviewError> {
        if buf.is_empty() {
            return Ok(());
        }
        out.push_str(&tb.wrap_insertion(buf)?);
        *ins_cnt += 1;
        buf.clear();
        Ok(())
    };

    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut del_depth = 0usize;
    let mut protected_depth = 0usize;
    let mut protected_start = 0usize;
    let mut hyperlink_depth = 0usize;
    let mut complex_field_depth = 0usize;

    let mut run_depth = 0usize;
    let mut run_start: Option<usize> = None;
    let mut run_has_protected = false;
    let mut run_fld_begin = false;
    let mut run_fld_end = false;
    let mut bm_slots: Vec<BookmarkSlot> = Vec::new();
    let mut bm_open_slot_stack: Vec<usize> = Vec::new();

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
                if qn.as_ref() == "w:p" {
                    p_depth += 1;
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qn.as_ref() == "w:pPr"
                    && protected_depth == 0
                    && del_depth == 0
                    && hyperlink_depth == 0
                {
                    ppr_depth += 1;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:del" && protected_depth == 0 {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }

                if protected_depth > 0 {
                    if matches!(
                        qn.as_ref(),
                        "m:oMath"
                            | "m:oMathPara"
                            | "w:drawing"
                            | "w:sdt"
                            | "w:fldSimple"
                            | "mc:AlternateContent"
                            | "w:hyperlink"
                    ) {
                        protected_depth += 1;
                    }
                    continue;
                }

                if run_depth == 0
                    && matches!(
                        qn.as_ref(),
                        "m:oMath"
                            | "m:oMathPara"
                            | "w:drawing"
                            | "w:sdt"
                            | "w:fldSimple"
                            | "mc:AlternateContent"
                    )
                {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    protected_depth = 1;
                    protected_start = ev_start;
                    continue;
                }

                if run_depth == 0 && qn.as_ref() == "w:hyperlink" {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    if complex_field_depth > 0 {
                        protected_depth = 1;
                        protected_start = ev_start;
                    } else {
                        hyperlink_depth += 1;
                        body.push_str(&para_xml[ev_start..ev_end]);
                    }
                    continue;
                }

                if run_depth == 0 && matches!(qn.as_ref(), "w:bookmarkStart" | "w:bookmarkEnd") {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    let slot_idx = bm_slots.len();
                    bm_slots.push(BookmarkSlot {
                        body_offset: body.len(),
                        is_start: qn.as_ref() == "w:bookmarkStart",
                        id: wordx_span::attr_value_lossy(e, "w:id"),
                        tag_xml: para_xml[ev_start..ev_end].to_string(),
                        close_tag: None,
                    });
                    bm_open_slot_stack.push(slot_idx);
                    continue;
                }

                if qn.as_ref() == "w:r" {
                    run_depth += 1;
                    if run_depth == 1 {
                        run_start = Some(ev_start);
                        run_has_protected = false;
                        run_fld_begin = false;
                        run_fld_end = false;
                    }
                    continue;
                }

                if run_depth == 1 {
                    match qn.as_ref() {
                        "w:drawing"
                        | "w:pict"
                        | "w:object"
                        | "w:instrText"
                        | "w:ruby"
                        | "mc:AlternateContent" => {
                            run_has_protected = true;
                        }
                        "w:fldChar" => {
                            run_has_protected = true;
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:fldCharType" {
                                    match a.value.as_ref() {
                                        "begin" => run_fld_begin = true,
                                        "end" => run_fld_end = true,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if p_depth != 1 || ppr_depth > 0 || del_depth > 0 || protected_depth > 0 {
                    continue;
                }
                if run_depth == 1 {
                    match qn.as_ref() {
                        "w:drawing" | "w:pict" | "w:object" | "w:ruby" | "mc:AlternateContent" => {
                            run_has_protected = true;
                        }
                        "w:fldChar" => {
                            run_has_protected = true;
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:fldCharType" {
                                    match a.value.as_ref() {
                                        "begin" => run_fld_begin = true,
                                        "end" => run_fld_end = true,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                } else if run_depth == 0
                    && matches!(qn.as_ref(), "w:bookmarkStart" | "w:bookmarkEnd")
                {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    bm_slots.push(BookmarkSlot {
                        body_offset: body.len(),
                        is_start: qn.as_ref() == "w:bookmarkStart",
                        id: wordx_span::attr_value_lossy(e, "w:id"),
                        tag_xml: para_xml[ev_start..ev_end].to_string(),
                        close_tag: None,
                    });
                } else if run_depth == 0
                    && matches!(
                        qn.as_ref(),
                        "m:oMath" | "m:oMathPara" | "w:drawing" | "w:fldSimple" | "w:hyperlink"
                    )
                {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    body.push_str(&para_xml[ev_start..ev_end]);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "w:p" {
                    p_depth = p_depth.saturating_sub(1);
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qn.as_ref() == "w:pPr" && ppr_depth > 0 {
                    ppr_depth -= 1;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:del" && del_depth > 0 {
                    del_depth -= 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if protected_depth > 0 {
                    if matches!(
                        qn.as_ref(),
                        "m:oMath"
                            | "m:oMathPara"
                            | "w:drawing"
                            | "w:sdt"
                            | "w:fldSimple"
                            | "mc:AlternateContent"
                            | "w:hyperlink"
                    ) {
                        protected_depth -= 1;
                        if protected_depth == 0 {
                            body.push_str(&para_xml[protected_start..ev_end]);
                        }
                    }
                    continue;
                }
                if qn.as_ref() == "w:hyperlink" && hyperlink_depth > 0 {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    body.push_str(&para_xml[ev_start..ev_end]);
                    hyperlink_depth -= 1;
                    continue;
                }
                if run_depth == 0 && matches!(qn.as_ref(), "w:bookmarkStart" | "w:bookmarkEnd") {
                    if let Some(slot_idx) = bm_open_slot_stack.pop()
                        && let Some(slot) = bm_slots.get_mut(slot_idx)
                    {
                        slot.close_tag = Some(if qn.as_ref() == "w:bookmarkStart" {
                            "</w:bookmarkStart>"
                        } else {
                            "</w:bookmarkEnd>"
                        });
                    }
                    continue;
                }
                if qn.as_ref() == "w:r" && run_depth > 0 {
                    run_depth -= 1;
                    if run_depth == 0
                        && let Some(rs) = run_start.take()
                    {
                        let run_xml = &para_xml[rs..ev_end];
                        if run_fld_begin {
                            flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                            complex_field_depth += 1;
                            body.push_str(run_xml);
                        } else if run_fld_end {
                            flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                            complex_field_depth = complex_field_depth.saturating_sub(1);
                            body.push_str(run_xml);
                        } else if complex_field_depth > 0 || run_has_protected {
                            flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                            body.push_str(run_xml);
                        } else {
                            buffered_runs.push_str(run_xml);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
    let final_body = if bm_slots.is_empty() {
        body
    } else {
        splice_remapped_bookmarks(body, &bm_slots, bm_remapper)
    };
    Ok(format!("<w:p>{new_ppr}{final_body}</w:p>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accept::{RevisionFilter, accept_all_revisions, reject_revisions};
    use wordx_cite::validate_citations;

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>{body}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#
        )
    }

    #[test]
    fn identical_documents_produce_zero_patches_and_byte_identity() {
        let doc = wrap_doc(
            r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:t>Unchanged paragraph.</w:t></w:r></w:p>"#,
        );
        let (diffed, rep) =
            diff_documents(&doc, &doc, "Reviewer", Some("2026-11-30T00:00:00Z")).unwrap();
        assert_eq!(diffed, doc);
        assert_eq!(rep.paragraphs_unchanged, 1);
        assert_eq!(rep.paragraphs_modified, 0);
        assert_eq!(rep.paragraphs_inserted, 0);
        assert_eq!(rep.paragraphs_deleted, 0);
        assert_eq!(rep.insertions, 0);
        assert_eq!(rep.deletions, 0);
    }

    #[test]
    fn word_level_diff_round_trips_through_accept_and_reject() {
        let old_doc = wrap_doc(concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:t>The quick brown fox jumps.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Removed middle paragraph.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Closing remarks.</w:t></w:r></w:p>"#,
        ));
        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:t>The slow red fox leaps high.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Inserted fresh paragraph.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Closing remarks.</w:t></w:r></w:p>"#,
        ));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Editor", Some("2026-11-30T12:00:00Z")).unwrap();
        assert_eq!(rep.paragraphs_unchanged, 1);
        assert!(rep.insertions > 0);
        assert!(rep.deletions > 0);

        let old_idx = DocumentIndex::parse(&old_doc).unwrap();
        let new_idx = DocumentIndex::parse(&new_doc).unwrap();
        let diff_idx = DocumentIndex::parse(&diffed).unwrap();

        // Byte-identical <w:document ...> root tag preserved.
        assert_eq!(
            diff_idx.root_open_tag_span.slice(&diffed),
            old_idx.root_open_tag_span.slice(&old_doc)
        );
        assert!(diff_idx.ignorable_ok);

        // Accepting all revisions on diffed yields new_doc's text!
        let (accepted, _) = accept_all_revisions(&diffed, &diff_idx).unwrap();
        let acc_idx = DocumentIndex::parse(&accepted).unwrap();
        let acc_texts: Vec<&str> = acc_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        let new_texts: Vec<&str> = new_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(acc_texts, new_texts);

        // Rejecting all revisions on diffed restores old_doc's text!
        let (rejected, _) =
            reject_revisions(&diffed, &diff_idx, &RevisionFilter::default(), true).unwrap();
        let rej_idx = DocumentIndex::parse(&rejected).unwrap();
        let rej_texts: Vec<&str> = rej_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        let old_texts: Vec<&str> = old_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(rej_texts, old_texts);
    }

    #[test]
    fn preserves_omath_drawings_and_zotero_fields_strictly_outside_revisions() {
        let zotero = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
        );
        let old_doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:r><w:t xml:space="preserve">Previous work </w:t></w:r>{z}<w:r><w:t xml:space="preserve"> gives </w:t></w:r><m:oMath><m:r><m:t>Q</m:t></m:r></m:oMath><w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><w:inline/></w:drawing></w:r><w:r><w:t>Fig. 1 old caption.</w:t></w:r></w:p>"#
            ),
            z = zotero
        ));
        let new_doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:r><w:t xml:space="preserve">Recent work </w:t></w:r>{z}<w:r><w:t xml:space="preserve"> yields </w:t></w:r><m:oMath><m:r><m:t>Q</m:t></m:r></m:oMath><w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><w:inline/></w:drawing></w:r><w:r><w:t>Fig. 1 updated caption.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">New equation </w:t></w:r><m:oMath><m:r><m:t>E=mc^2</m:t></m:r></m:oMath></w:p>"#
            ),
            z = zotero
        ));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Reviewer", Some("2026-11-30T00:00:00Z")).unwrap();
        assert_eq!(rep.paragraphs_modified, 2);
        assert_eq!(rep.paragraphs_inserted, 1);

        let idx = DocumentIndex::parse(&diffed).unwrap();
        assert!(idx.math_spans.iter().all(|m| !m.wrapped_in_revision));
        assert_eq!(idx.math_spans.len(), 2);
        assert!(idx.fields.iter().all(|f| !f.in_revision));
        assert!(validate_citations(&diffed, &idx).is_ok());
        assert_eq!(idx.drawing_count, 1);
        assert_eq!(idx.paragraphs[0].final_text, "Recent work 1 yields .");
        assert_eq!(idx.paragraphs[1].final_text, "Fig. 1 updated caption.");
    }

    #[test]
    fn aligns_inserted_paragraph_before_modified_paragraph_and_diffs_tables() {
        let old_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>The global adaptive solver converges slowly.</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Model A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>0.12</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
        ));
        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Motivation overview</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>The global adaptive solver converges rapidly.</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Model A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>0.18</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
        ));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Reviewer", Some("2026-11-30T00:00:00Z")).unwrap();
        assert_eq!(rep.paragraphs_inserted, 1);
        assert_eq!(rep.paragraphs_modified, 2); // 1 body para + 1 table cell para
        let idx = DocumentIndex::parse(&diffed).unwrap();
        assert_eq!(idx.paragraphs[0].final_text, "Introduction");
        assert_eq!(idx.paragraphs[1].final_text, "Motivation overview");
        assert_eq!(
            idx.paragraphs[2].final_text,
            "The global adaptive solver converges rapidly."
        );
        assert_eq!(idx.paragraphs[4].final_text, "0.18");
    }

    #[test]
    fn large_1500_plus_paragraph_anchor_alignment_handles_inserted_and_moved_chapters() {
        let make_para = |text: &str| format!(r#"<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"#);

        let mut old_body = String::new();
        for i in 0..1600usize {
            old_body.push_str(&make_para(&format!(
                "Section item {i:04} steady observation baseline value."
            )));
        }
        let old_doc = wrap_doc(&old_body);

        // Ch1 (0..500), Inserted Ch (100), Ch2 (500..800 with 510 & 720 edited),
        // Ch4 (1000..1600), Moved Ch3 (800..1000).
        let mut new_body = String::new();
        for i in 0..500usize {
            new_body.push_str(&make_para(&format!(
                "Section item {i:04} steady observation baseline value."
            )));
        }
        for i in 0..100usize {
            new_body.push_str(&make_para(&format!(
                "Inserted chapter paragraph {i:03} newly added context."
            )));
        }
        for i in 500..800usize {
            if i == 510 || i == 720 {
                new_body.push_str(&make_para(&format!(
                    "Section item {i:04} updated observation baseline value."
                )));
            } else {
                new_body.push_str(&make_para(&format!(
                    "Section item {i:04} steady observation baseline value."
                )));
            }
        }
        for i in 1000..1600usize {
            new_body.push_str(&make_para(&format!(
                "Section item {i:04} steady observation baseline value."
            )));
        }
        for i in 800..1000usize {
            new_body.push_str(&make_para(&format!(
                "Section item {i:04} steady observation baseline value."
            )));
        }
        let new_doc = wrap_doc(&new_body);

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Reviewer", Some("2026-12-01T00:00:00Z")).unwrap();
        assert_eq!(rep.paragraphs_unchanged, 1398);
        assert_eq!(rep.paragraphs_modified, 2);
        assert_eq!(rep.paragraphs_inserted, 300);
        assert_eq!(rep.paragraphs_deleted, 200);

        let old_idx = DocumentIndex::parse(&old_doc).unwrap();
        let new_idx = DocumentIndex::parse(&new_doc).unwrap();
        let diff_idx = DocumentIndex::parse(&diffed).unwrap();

        let (accepted, _) = accept_all_revisions(&diffed, &diff_idx).unwrap();
        let acc_idx = DocumentIndex::parse(&accepted).unwrap();
        let acc_texts: Vec<&str> = acc_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        let new_texts: Vec<&str> = new_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(acc_texts, new_texts);

        let (rejected, _) =
            reject_revisions(&diffed, &diff_idx, &RevisionFilter::default(), true).unwrap();
        let rej_idx = DocumentIndex::parse(&rejected).unwrap();
        let rej_texts: Vec<&str> = rej_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        let old_texts: Vec<&str> = old_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(rej_texts, old_texts);
    }

    #[test]
    fn long_900_word_paragraph_retains_word_level_diff_via_myers() {
        let old_words: Vec<String> = (0..900usize).map(|i| format!("token{i:04}")).collect();
        let mut new_words = old_words.clone();
        // Scattered single-word edits near ends and middle so mid_m * mid_n >> 250_000.
        new_words[5] = "revisedA".to_string();
        new_words[450] = "revisedB".to_string();
        new_words[895] = "revisedC".to_string();

        let old_text = old_words.join(" ");
        let new_text = new_words.join(" ");
        let old_doc = wrap_doc(&format!(r#"<w:p><w:r><w:t>{old_text}</w:t></w:r></w:p>"#));
        let new_doc = wrap_doc(&format!(r#"<w:p><w:r><w:t>{new_text}</w:t></w:r></w:p>"#));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Editor", Some("2026-12-01T00:00:00Z")).unwrap();
        assert_eq!(rep.paragraphs_modified, 1);
        assert_eq!(rep.deletions, 3);
        assert_eq!(rep.insertions, 3);

        let diff_idx = DocumentIndex::parse(&diffed).unwrap();
        let revs = crate::accept::list_revisions(&diffed, &diff_idx);
        assert_eq!(revs.len(), 6);
        assert!(revs.iter().all(|r| r.text.len() < 32));

        let (accepted, _) = accept_all_revisions(&diffed, &diff_idx).unwrap();
        let acc_idx = DocumentIndex::parse(&accepted).unwrap();
        assert_eq!(acc_idx.paragraphs[0].final_text, new_text);

        let (rejected, _) =
            reject_revisions(&diffed, &diff_idx, &RevisionFilter::default(), true).unwrap();
        let rej_idx = DocumentIndex::parse(&rejected).unwrap();
        assert_eq!(rej_idx.paragraphs[0].final_text, old_text);
    }

    #[test]
    fn gap_alignment_and_existing_redline_parity() {
        // Exercise length-ratio short-circuit (3 vs 45 tokens), math compatibility, and Modify pairing.
        let long_tail: Vec<String> = (0..45usize).map(|i| format!("extra{i:02}")).collect();
        let long_para = long_tail.join(" ");
        let old_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Anchor start</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Short removed line</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Climate sensitivity depends on cloud feedback.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Anchor end</w:t></w:r></w:p>"#,
        ));
        let new_doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:r><w:t>Anchor start</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>{long}</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Climate sensitivity depends on aerosol feedback.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Anchor end</w:t></w:r></w:p>"#,
            ),
            long = long_para
        ));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Reviewer", Some("2026-12-01T00:00:00Z")).unwrap();
        assert_eq!(rep.paragraphs_unchanged, 2);
        assert_eq!(rep.paragraphs_deleted, 1);
        assert_eq!(rep.paragraphs_inserted, 1);
        assert_eq!(rep.paragraphs_modified, 1);

        let diff_idx = DocumentIndex::parse(&diffed).unwrap();
        let (accepted, _) = accept_all_revisions(&diffed, &diff_idx).unwrap();
        let acc_idx = DocumentIndex::parse(&accepted).unwrap();
        let acc_texts: Vec<&str> = acc_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(
            acc_texts,
            vec![
                "Anchor start",
                long_para.as_str(),
                "Climate sensitivity depends on aerosol feedback.",
                "Anchor end",
            ]
        );

        // Parity check for compute_word_diff: multi-word replacement merges whitespace & puts Delete before Insert.
        let spans = compute_word_diff("alpha beta gamma delta", "alpha one two delta");
        assert_eq!(spans.len(), 4);
        assert!(matches!(spans[0], DiffSpan::Equal { .. }));
        assert!(matches!(spans[1], DiffSpan::Delete { .. }));
        assert!(matches!(spans[2], DiffSpan::Insert { .. }));
        assert!(matches!(spans[3], DiffSpan::Equal { .. }));
    }

    #[test]
    fn cjk_tokenization_and_word_diff_reuse_unchanged_characters() {
        assert_eq!(tokenize_for_diff("ModelA模式"), vec!["ModelA", "模", "式"]);
        let old_s = "实验样本处理流程在高温条件下表现稳定";
        let new_s = "高温条件下实验样本处理流程显著优化稳定";
        let spans = compute_word_diff(old_s, new_s);
        let equal_texts: Vec<&str> = spans
            .iter()
            .filter_map(|sp| match *sp {
                DiffSpan::Equal {
                    old_start, old_end, ..
                } => Some(&old_s[old_start..old_end]),
                _ => None,
            })
            .collect();
        assert!(equal_texts.contains(&"实验样本处理流程"), "{equal_texts:?}");
        assert!(equal_texts.contains(&"稳定"), "{equal_texts:?}");
    }

    #[test]
    fn inserted_paragraph_preserves_field_wrapped_and_standalone_hyperlinks() {
        let old_doc = wrap_doc(r#"<w:p><w:r><w:t>Anchor.</w:t></w:r></w:p>"#);
        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Anchor.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="TOC1"/></w:pPr>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> HYPERLINK \l "_Toc123" </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:hyperlink w:anchor="_Toc123"><w:r><w:t>1. Introduction</w:t></w:r></w:hyperlink>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:hyperlink r:id="rId5"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>Example</w:t></w:r></w:hyperlink>"#,
            r#"<w:r><w:t> for details.</w:t></w:r></w:p>"#,
        ));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Editor", Some("2026-12-02T00:00:00Z")).unwrap();
        wordx_span::verify_well_formed_xml(&diffed).unwrap();
        assert_eq!(rep.paragraphs_inserted, 2);

        // Verify balanced <w:fldChar begin/end> and that <w:hyperlink> is NEVER inside <w:ins>.
        let mut reader = Reader::from_str(&diffed);
        reader.config_mut().trim_text(false);
        let mut ins_depth = 0usize;
        let mut fld_begins = 0usize;
        let mut fld_ends = 0usize;
        let mut hyperlink_count = 0usize;
        loop {
            match reader.read_event().unwrap() {
                Event::Eof => break,
                Event::Start(ref e) => match e.name().as_ref() {
                    "w:ins" => ins_depth += 1,
                    "w:hyperlink" => {
                        assert_eq!(ins_depth, 0, "<w:hyperlink> must never be inside <w:ins>");
                        hyperlink_count += 1;
                    }
                    _ => {}
                },
                Event::End(ref e) => {
                    if e.name().as_ref() == "w:ins" {
                        ins_depth = ins_depth.saturating_sub(1);
                    }
                }
                Event::Empty(ref e) => {
                    if e.name().as_ref() == "w:fldChar" {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "w:fldCharType" {
                                match a.value.as_ref() {
                                    "begin" => fld_begins += 1,
                                    "end" => fld_ends += 1,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        assert_eq!(fld_begins, 1);
        assert_eq!(fld_ends, 1);
        assert_eq!(hyperlink_count, 2);

        let diff_idx = DocumentIndex::parse(&diffed).unwrap();
        assert_eq!(diff_idx.paragraphs[1].final_text, "1. Introduction");
        assert_eq!(
            diff_idx.paragraphs[2].final_text,
            "See Example for details."
        );

        let (accepted, _) = accept_all_revisions(&diffed, &diff_idx).unwrap();
        wordx_span::verify_well_formed_xml(&accepted).unwrap();
        let acc_idx = DocumentIndex::parse(&accepted).unwrap();
        assert_eq!(acc_idx.paragraphs[1].final_text, "1. Introduction");
        assert_eq!(acc_idx.paragraphs[2].final_text, "See Example for details.");
    }

    #[test]
    fn diff_splitting_existing_ins_allocates_unique_rev_ids_and_avoids_empty_shells() {
        let old_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>alpha beta gamma delta</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="6" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>one two</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:t>three four</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let new_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>alpha X gamma Y</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>one</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:t>three Z</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let (diffed, _) =
            diff_documents(old_doc, new_doc, "Reviewer", Some("2026-12-01T00:00:00Z")).unwrap();
        let diff_idx = crate::track::assert_clean_ins_xml(&diffed, "diff_split_ins");
        assert_eq!(diff_idx.paragraphs[0].final_text, "alpha X gamma Y");
    }

    #[test]
    fn multi_table_diff_handles_edits_unchanged_unequal_counts_and_textboxes() {
        let old_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Report intro</w:t></w:r></w:p>"#,
            // Table 0: 1 modified cell, 1 unchanged cell.
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>Metric A</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>10.5 ms</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            // Table 1: completely unchanged.
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>Constant</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>42</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            // Table 2: cell with nested textbox paragraph (must be ignored by table diff) + edited cell.
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:pict><v:rect id="CellBox"><v:textbox><w:txbxContent><w:p><w:r><w:t>Old textbox note</w:t></w:r></w:p></w:txbxContent></v:textbox></v:rect></w:pict></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Status pending</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
        ));

        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Report intro</w:t></w:r></w:p>"#,
            // Table 0: cell (0,1) edited.
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>Metric A</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>8.2 ms</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            // Table 1: unchanged.
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>Constant</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>42</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            // Table 2: textbox text changed (ignored) + cell (0,1) edited.
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:pict><v:rect id="CellBox"><v:textbox><w:txbxContent><w:p><w:r><w:t>New textbox note</w:t></w:r></w:p></w:txbxContent></v:textbox></v:rect></w:pict></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Status complete</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            // Table 3: extra table beyond shared_tables (must not panic or alter counters).
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>Extra table cell</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
        ));

        let old_idx = DocumentIndex::parse(&old_doc).unwrap();
        let new_idx = DocumentIndex::parse(&new_doc).unwrap();
        assert_eq!(old_idx.tables.len(), 3);
        assert_eq!(new_idx.tables.len(), 4);
        assert!(
            old_idx
                .paragraphs
                .iter()
                .any(|p| p.in_table && p.in_textbox && p.final_text == "Old textbox note"),
            "fixture must include an in_table && in_textbox paragraph"
        );

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Reviewer", Some("2026-12-01T00:00:00Z")).unwrap();
        wordx_span::verify_well_formed_xml(&diffed).unwrap();

        // 1 body para unchanged + 3 unchanged regular table cells + 1 outer empty cell para holding the textbox = 5 unchanged;
        // 2 modified regular table cells (Table 0 col 1: "10"->"8", "5"->"2"; Table 2 col 1: "pending"->"complete"); textbox para excluded.
        assert_eq!(rep.paragraphs_unchanged, 5);
        assert_eq!(rep.paragraphs_modified, 2);
        assert_eq!(rep.paragraphs_inserted, 0);
        assert_eq!(rep.paragraphs_deleted, 0);
        assert_eq!(rep.insertions, 3);
        assert_eq!(rep.deletions, 3);

        let diff_idx = DocumentIndex::parse(&diffed).unwrap();
        assert_eq!(
            diff_idx.root_open_tag_span.slice(&diffed),
            old_idx.root_open_tag_span.slice(&old_doc)
        );
        // Textbox paragraph inside Table 2 must remain untouched (no revision applied).
        assert!(
            diff_idx
                .paragraphs
                .iter()
                .any(|p| p.in_table && p.in_textbox && p.final_text == "Old textbox note")
        );

        // Accept round-trip: all non-textbox paragraphs in body + shared tables match new_doc.
        let (accepted, _) = accept_all_revisions(&diffed, &diff_idx).unwrap();
        wordx_span::verify_well_formed_xml(&accepted).unwrap();
        let acc_idx = DocumentIndex::parse(&accepted).unwrap();
        let acc_regular: Vec<&str> = acc_idx
            .paragraphs
            .iter()
            .filter(|p| !p.in_textbox)
            .map(|p| p.final_text.as_str())
            .collect();
        let new_shared_regular: Vec<&str> = new_idx
            .paragraphs
            .iter()
            .filter(|p| !p.in_textbox && p.table_idx.is_none_or(|ti| ti < 3))
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(acc_regular, new_shared_regular);

        // Reject round-trip: restores old_doc text across all paragraphs.
        let (rejected, _) =
            reject_revisions(&diffed, &diff_idx, &RevisionFilter::default(), true).unwrap();
        wordx_span::verify_well_formed_xml(&rejected).unwrap();
        let rej_idx = DocumentIndex::parse(&rejected).unwrap();
        let rej_texts: Vec<&str> = rej_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .collect();
        let old_texts: Vec<&str> = old_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(rej_texts, old_texts);

        // Edge case: shared_tables == 0 (old has 0 tables, new has 1 table).
        let no_tbl_old = wrap_doc(r#"<w:p><w:r><w:t>Plain body</w:t></w:r></w:p>"#);
        let one_tbl_new = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Plain body</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        ));
        let (zero_shared_diffed, zero_shared_rep) = diff_documents(
            &no_tbl_old,
            &one_tbl_new,
            "Reviewer",
            Some("2026-12-01T00:00:00Z"),
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&zero_shared_diffed).unwrap();
        assert_eq!(zero_shared_diffed, no_tbl_old);
        assert_eq!(zero_shared_rep.paragraphs_unchanged, 1);
        assert_eq!(zero_shared_rep.paragraphs_modified, 0);
    }

    #[test]
    #[ignore = "release performance benchmark; run with --release -- --ignored --nocapture"]
    fn bench_diff_many_tables() {
        use std::fmt::Write as _;
        use std::time::Instant;

        const TABLE_COUNT: usize = 100;
        const ROWS_PER_TABLE: usize = 5;
        const COLS_PER_TABLE: usize = 4;
        const BODY_PARAS_PER_SECTION: usize = 30;
        const ITERATIONS: usize = 20;

        let build_doc = |edited: bool| {
            let mut body = String::with_capacity(512 * 1024);
            for t in 0..TABLE_COUNT {
                for p in 0..BODY_PARAS_PER_SECTION {
                    let _ = write!(
                        body,
                        r#"<w:p><w:r><w:t>Section {t:03} body paragraph {p:02} steady baseline content.</w:t></w:r></w:p>"#
                    );
                }
                body.push_str("<w:tbl>");
                for r in 0..ROWS_PER_TABLE {
                    body.push_str("<w:tr>");
                    for c in 0..COLS_PER_TABLE {
                        let value = if edited && t % 10 == 0 && r == 0 && c == 1 {
                            format!("T{t:03}R{r}C{c} updated")
                        } else {
                            format!("T{t:03}R{r}C{c} baseline")
                        };
                        let _ = write!(
                            body,
                            r#"<w:tc><w:p><w:r><w:t>{value}</w:t></w:r></w:p></w:tc>"#
                        );
                    }
                    body.push_str("</w:tr>");
                }
                body.push_str("</w:tbl>");
            }
            wrap_doc(&body)
        };

        let old_doc = build_doc(false);
        let new_doc = build_doc(true);

        // Sanity-check fixture shape: 100 tables and 5,000 total paragraphs.
        let old_idx = DocumentIndex::parse(&old_doc).unwrap();
        assert_eq!(old_idx.tables.len(), TABLE_COUNT);
        assert_eq!(old_idx.paragraphs.len(), 5_000);

        // Warm-up run.
        let (_, warmup_rep) =
            diff_documents(&old_doc, &new_doc, "Bench", Some("2026-12-01T00:00:00Z")).unwrap();
        assert_eq!(warmup_rep.paragraphs_modified, 10);
        assert_eq!(warmup_rep.paragraphs_unchanged, 4_990);

        let mut durations_us = Vec::with_capacity(ITERATIONS);
        let mut last_rep = warmup_rep;
        for _ in 0..ITERATIONS {
            let start = Instant::now();
            let (_, rep) =
                diff_documents(&old_doc, &new_doc, "Bench", Some("2026-12-01T00:00:00Z")).unwrap();
            durations_us.push(start.elapsed().as_micros());
            last_rep = rep;
        }
        durations_us.sort_unstable();
        let median_us = durations_us[ITERATIONS / 2];
        let min_us = durations_us[0];
        let max_us = durations_us[ITERATIONS - 1];
        println!(
            "bench_diff_many_tables ({ITERATIONS} iters, {TABLE_COUNT} tables, 5000 paras): \
             median={:.2} ms, min={:.2} ms, max={:.2} ms, report={last_rep:?}",
            median_us as f64 / 1_000.0,
            min_us as f64 / 1_000.0,
            max_us as f64 / 1_000.0,
        );
    }

    #[test]
    fn diff_documents_preserves_inserted_ruby_and_alternate_content_runs() {
        let old_doc = wrap_doc(r#"<w:p><w:r><w:t>Keep</w:t></w:r></w:p>"#);
        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Keep</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:ruby><w:rubyPr/><w:rt><w:r><w:t>yi</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>一</w:t></w:r></w:rubyBase></w:ruby></w:r></w:p>"#,
            r#"<w:p><w:r><mc:AlternateContent><mc:Choice Requires="w14"><w:r><w:t>Choice</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>Fallback</w:t></w:r></mc:Fallback></mc:AlternateContent></w:r></w:p>"#,
        ));

        let (diffed, rep) =
            diff_documents(&old_doc, &new_doc, "Tester", Some("2026-01-01T00:00:00Z")).unwrap();
        wordx_span::verify_well_formed_part_xml(&diffed).unwrap();
        let idx = DocumentIndex::parse(&diffed).unwrap();
        assert_eq!(rep.paragraphs_inserted, 2);
        assert_eq!(idx.paragraphs.len(), 3);
        assert!(diffed.contains("<w:ruby>"));
        assert!(diffed.contains("</w:ruby></w:r>"));
        assert!(diffed.contains("<mc:AlternateContent>"));
        assert!(diffed.contains("</mc:AlternateContent></w:r>"));
    }

    #[test]
    fn diff_documents_remaps_bookmarks_handles_paired_tags_and_drops_unpaired_markers() {
        let old_doc = wrap_doc(
            r#"<w:p><w:bookmarkStart w:id="0" w:name="_GoBack"/><w:bookmarkEnd w:id="0"/><w:r><w:t>Keep</w:t></w:r></w:p>"#,
        );
        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:bookmarkStart w:id="5" w:name="CrossPara"/><w:r><w:t>Keep</w:t></w:r></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="0" w:name="_GoBack"/><w:bookmarkEnd w:id="0"/><w:r><w:t>Added self-closing</w:t></w:r></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="9" w:name="Sec2"></w:bookmarkStart><w:r><w:t>Added paired tags</w:t></w:r><w:bookmarkEnd w:id="9"></w:bookmarkEnd><w:bookmarkStart w:id="12" w:name="Sec3"/><w:r><w:t>More</w:t></w:r><w:bookmarkEnd w:id="12"/><w:bookmarkEnd w:id="5"></w:bookmarkEnd></w:p>"#,
        ));

        let (diffed, _) =
            diff_documents(&old_doc, &new_doc, "Tester", Some("2026-01-01T00:00:00Z")).unwrap();
        wordx_span::verify_well_formed_part_xml(&diffed).unwrap();
        let bm_issues =
            crate::validate_scan::PartValidationScan::scan("word/document.xml", &diffed)
                .bookmark_issues;
        assert!(bm_issues.is_empty(), "bookmark issues: {bm_issues:?}");
        let bms = crate::bookmarks::list_bookmarks(&diffed, true).unwrap();
        let sec2 = bms.iter().find(|b| b.name == "Sec2").unwrap();
        let sec3 = bms.iter().find(|b| b.name == "Sec3").unwrap();
        assert!(sec2.paired);
        assert!(sec3.paired);
        assert_eq!(sec2.id, "2");
        assert_eq!(sec3.id, "3");
        assert!(
            bms.iter()
                .any(|b| b.name == "_GoBack" && b.paired && b.id == "1")
        );
        assert!(!bms.iter().any(|b| b.name == "CrossPara"));
        assert!(diffed.contains(r#"w:name="Sec2"></w:bookmarkStart>"#));
        assert!(diffed.contains("</w:bookmarkEnd>"));
        assert!(!diffed.contains(r#"<w:bookmarkStart w:id="5""#));
        assert!(!diffed.contains(r#"<w:bookmarkEnd w:id="5""#));
    }
}
