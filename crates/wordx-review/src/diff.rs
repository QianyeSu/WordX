use std::collections::HashMap;

use chrono::Utc;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, EditableRun, ParagraphSpan, PatchSet,
    escape_xml_text, extract_editable_clusters, extract_para_style_template,
    inject_ppr_revision_marker, space_preserve_attr,
};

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
enum DiffSpan {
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
        .unwrap_or_else(|| Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string());

    let max_id = old_idx
        .revision_stats
        .max_id
        .max(new_idx.revision_stats.max_id);
    let mut tb = TrackChangeBuilder::new(author, &resolved_date, max_id);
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
                        author,
                        &resolved_date,
                        &mut report,
                    )?;
                    pending_inserts.clear();
                }
                let changed = diff_paragraph_pair(
                    old_doc_xml,
                    new_doc_xml,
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
                        author,
                        &resolved_date,
                        &mut report,
                    )?;
                    pending_inserts.clear();
                }
                mark_paragraph_deleted(
                    old_doc_xml,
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
    for tbl_i in 0..shared_tables {
        let mut old_cells: HashMap<(Option<usize>, Option<usize>), Vec<&ParagraphSpan>> =
            HashMap::new();
        let mut new_cells: HashMap<(Option<usize>, Option<usize>), Vec<&ParagraphSpan>> =
            HashMap::new();

        for p in &old_idx.paragraphs {
            if p.in_table && !p.in_textbox && p.table_idx == Some(tbl_i) {
                old_cells.entry((p.row_idx, p.col_idx)).or_default().push(p);
            }
        }
        for p in &new_idx.paragraphs {
            if p.in_table && !p.in_textbox && p.table_idx == Some(tbl_i) {
                new_cells.entry((p.row_idx, p.col_idx)).or_default().push(p);
            }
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
                    let changed =
                        diff_paragraph_pair(old_doc_xml, new_doc_xml, op, np, patches, tb, report)?;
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
                if qn.as_ref() == b"w:body" {
                    body_depth += 1;
                } else if body_depth == 1 {
                    if inner_depth == 0 && qn.as_ref() == b"w:sectPr" {
                        patches.insert_at(ev_start, inserted.to_string());
                        return Ok(());
                    }
                    inner_depth += 1;
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:body" && body_depth == 0 {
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
                } else if body_depth == 1 && inner_depth == 0 && qn.as_ref() == b"w:sectPr" {
                    patches.insert_at(ev_start, inserted.to_string());
                    return Ok(());
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:body" && body_depth == 1 {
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

fn token_dice_similarity(a: &str, b: &str) -> f64 {
    let ta: Vec<&str> = tokenize_for_diff(a)
        .into_iter()
        .filter(|t| !t.chars().all(char::is_whitespace))
        .collect();
    let tb: Vec<&str> = tokenize_for_diff(b)
        .into_iter()
        .filter(|t| !t.chars().all(char::is_whitespace))
        .collect();
    if ta.is_empty() && tb.is_empty() {
        return 1.0;
    }
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let mut counts_b: HashMap<&str, usize> = HashMap::new();
    for tok in &tb {
        *counts_b.entry(*tok).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for tok in &ta {
        if let Some(c) = counts_b.get_mut(*tok) {
            if *c > 0 {
                *c -= 1;
                overlap += 1;
            }
        }
    }
    (2.0 * overlap as f64) / ((ta.len() + tb.len()) as f64)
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
        for (ai, aj) in anchors
            .into_iter()
            .chain(std::iter::once((mid_m, mid_n)))
        {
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

fn compute_exact_lcs_anchors(
    a: &[&ParagraphSpan],
    b: &[&ParagraphSpan],
) -> Vec<(usize, usize)> {
    let m = a.len();
    let n = b.len();
    if m == 0 || n == 0 {
        return Vec::new();
    }
    if m.saturating_mul(n) > 1_000_000 {
        // Greedy monotonic anchor fallback for huge documents.
        let mut anchors = Vec::new();
        let mut j_cur = 0usize;
        for (i, pa) in a.iter().enumerate() {
            if let Some(rel) = b[j_cur..].iter().position(|pb| para_exact_eq(pa, pb)) {
                let j = j_cur + rel;
                anchors.push((i, j));
                j_cur = j + 1;
                if j_cur >= n {
                    break;
                }
            }
        }
        return anchors;
    }

    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            let idx = i * cols + j;
            if para_exact_eq(a[i], b[j]) {
                dp[idx] = dp[(i + 1) * cols + (j + 1)] + 1;
            } else {
                dp[idx] = dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)]);
            }
        }
    }

    let mut anchors = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < m && j < n {
        if para_exact_eq(a[i], b[j]) {
            anchors.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    anchors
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

    // Weighted monotonic DP pairing similar paragraphs in the gap.
    let cols = c + 1;
    let mut dp = vec![0.0f64; (r + 1) * cols];
    let mut sim_cache = vec![-1.0f64; r * c];

    for i in 0..r {
        for j in 0..c {
            let a = old_p[o_start + i];
            let b = new_p[n_start + j];
            if para_compatible_for_inline_diff(a, b) {
                let s = token_dice_similarity(&a.final_text, &b.final_text);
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

fn diff_paragraph_pair(
    old_doc_xml: &str,
    new_doc_xml: &str,
    old_p: &ParagraphSpan,
    new_p: &ParagraphSpan,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
    report: &mut DiffReport,
) -> Result<bool, ReviewError> {
    let old_clusters = extract_editable_clusters(old_doc_xml, old_p.span)?;
    let new_clusters = extract_editable_clusters(new_doc_xml, new_p.span)?;

    if old_clusters.is_empty() && new_clusters.is_empty() {
        return Ok(false);
    }

    let mut changed = false;

    if old_clusters.len() == new_clusters.len() {
        for (oc, nc) in old_clusters.iter().zip(new_clusters.iter()) {
            if oc.combined_text != nc.combined_text {
                patch_cluster_diff(old_doc_xml, oc, Some(nc), &nc.combined_text, patches, tb, report)?;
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
            patch_cluster_diff(old_doc_xml, oc, Some(nc), &nc.combined_text, patches, tb, report)?;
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
    if cluster.runs.is_empty() {
        return Ok(());
    }
    let mut del_runs = String::new();
    for r in &cluster.runs {
        del_runs.push_str(&build_run_with_rpr(r.rpr_xml.as_deref(), &r.text, true));
    }
    let del_xml = tb.wrap_deletion(&del_runs)?;
    report.deletions += 1;

    let first = cluster.runs.first().unwrap();
    let last = cluster.runs.last().unwrap();
    if let Some(ins) = &cluster.ins_wrapper {
        let at_start = first.run_span.start == ins.ins_span.start + ins.open_tag.len();
        let at_end = last.run_span.end + "</w:ins>".len() == ins.ins_span.end;
        let s = if at_start {
            ins.ins_span.start
        } else {
            first.run_span.start
        };
        let e = if at_end {
            ins.ins_span.end
        } else {
            last.run_span.end
        };
        let mut repl = String::new();
        if !at_start {
            repl.push_str("</w:ins>");
        }
        repl.push_str(&del_xml);
        if !at_end {
            repl.push_str(&ins.open_tag);
        }
        patches.replace(ByteSpan { start: s, end: e }, repl);
    } else {
        patches.replace(
            ByteSpan {
                start: first.run_span.start,
                end: last.run_span.end,
            },
            del_xml,
        );
    }
    Ok(())
}

fn mark_paragraph_deleted(
    old_doc_xml: &str,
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
    let clusters = extract_editable_clusters(old_doc_xml, old_p.span)?;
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
    let fallback_rpr = old_cluster
        .runs
        .first()
        .and_then(|r| r.rpr_xml.as_deref());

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
                        rebuilt.push_str(&ins.open_tag);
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

    let first_run = old_cluster.runs.first().unwrap();
    let last_run = old_cluster.runs.last().unwrap();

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
            final_xml.push_str(&ins.open_tag);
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

fn build_run_with_rpr(rpr_xml: Option<&str>, text: &str, is_del: bool) -> String {
    let rpr = rpr_xml.unwrap_or("");
    let tag = if is_del { "w:delText" } else { "w:t" };
    let space_attr = space_preserve_attr(text);
    let escaped = escape_xml_text(text);
    format!("<w:r>{rpr}<{tag}{space_attr}>{escaped}</{tag}></w:r>")
}

/// Tokenizes `text` into contiguous byte-offset tokens: whitespace runs,
/// alphanumeric/underscore word runs, and individual punctuation characters.
fn tokenize_for_diff(text: &str) -> Vec<&str> {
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
        } else if ch.is_alphanumeric() || ch == '_' {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if next_ch.is_alphanumeric() || next_ch == '_' {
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

fn token_offsets<'a>(base: &'a str, tokens: &[&'a str]) -> Vec<(usize, usize)> {
    let base_ptr = base.as_ptr() as usize;
    tokens
        .iter()
        .map(|t| {
            let s = (t.as_ptr() as usize) - base_ptr;
            (s, s + t.len())
        })
        .collect()
}

fn compute_word_diff(old_text: &str, new_text: &str) -> Vec<DiffSpan> {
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

    let m = old_toks.len();
    let n = new_toks.len();

    let mut prefix = 0usize;
    while prefix < m && prefix < n && old_toks[prefix] == new_toks[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (m - prefix)
        && suffix < (n - prefix)
        && old_toks[m - 1 - suffix] == new_toks[n - 1 - suffix]
    {
        suffix += 1;
    }

    let mut raw: Vec<DiffSpan> = Vec::new();
    if prefix > 0 {
        raw.push(DiffSpan::Equal {
            old_start: 0,
            old_end: old_offs[prefix - 1].1,
            new_start: 0,
            new_end: new_offs[prefix - 1].1,
        });
    }

    let mid_m = m - prefix - suffix;
    let mid_n = n - prefix - suffix;

    if mid_m == 0 && mid_n > 0 {
        raw.push(DiffSpan::Insert {
            new_start: new_offs[prefix].0,
            new_end: new_offs[prefix + mid_n - 1].1,
        });
    } else if mid_n == 0 && mid_m > 0 {
        raw.push(DiffSpan::Delete {
            old_start: old_offs[prefix].0,
            old_end: old_offs[prefix + mid_m - 1].1,
        });
    } else if mid_m > 0 && mid_n > 0 {
        if mid_m.saturating_mul(mid_n) > 250_000 {
            raw.push(DiffSpan::Delete {
                old_start: old_offs[prefix].0,
                old_end: old_offs[prefix + mid_m - 1].1,
            });
            raw.push(DiffSpan::Insert {
                new_start: new_offs[prefix].0,
                new_end: new_offs[prefix + mid_n - 1].1,
            });
        } else {
            let cols = mid_n + 1;
            let mut dp = vec![0u32; (mid_m + 1) * cols];
            for i in (0..mid_m).rev() {
                for j in (0..mid_n).rev() {
                    let idx = i * cols + j;
                    if old_toks[prefix + i] == new_toks[prefix + j] {
                        dp[idx] = dp[(i + 1) * cols + (j + 1)] + 1;
                    } else {
                        dp[idx] = dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)]);
                    }
                }
            }

            let mut i = 0usize;
            let mut j = 0usize;
            while i < mid_m && j < mid_n {
                if old_toks[prefix + i] == new_toks[prefix + j] {
                    let (os, oe) = old_offs[prefix + i];
                    let (ns, ne) = new_offs[prefix + j];
                    raw.push(DiffSpan::Equal {
                        old_start: os,
                        old_end: oe,
                        new_start: ns,
                        new_end: ne,
                    });
                    i += 1;
                    j += 1;
                } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                    let (os, oe) = old_offs[prefix + i];
                    raw.push(DiffSpan::Delete {
                        old_start: os,
                        old_end: oe,
                    });
                    i += 1;
                } else {
                    let (ns, ne) = new_offs[prefix + j];
                    raw.push(DiffSpan::Insert {
                        new_start: ns,
                        new_end: ne,
                    });
                    j += 1;
                }
            }
            while i < mid_m {
                let (os, oe) = old_offs[prefix + i];
                raw.push(DiffSpan::Delete {
                    old_start: os,
                    old_end: oe,
                });
                i += 1;
            }
            while j < mid_n {
                let (ns, ne) = new_offs[prefix + j];
                raw.push(DiffSpan::Insert {
                    new_start: ns,
                    new_end: ne,
                });
                j += 1;
            }
        }
    }

    if suffix > 0 {
        raw.push(DiffSpan::Equal {
            old_start: old_offs[m - suffix].0,
            old_end: old_offs[m - 1].1,
            new_start: new_offs[n - suffix].0,
            new_end: new_offs[n - 1].1,
        });
    }

    coalesce_diff_spans(old_text, raw)
}

fn coalesce_diff_spans(old_text: &str, raw: Vec<DiffSpan>) -> Vec<DiffSpan> {
    // 1. Merge adjacent same-kind spans first.
    let mut merged = merge_adjacent(raw);

    // 2. Absorb pure-whitespace Equal spans sandwiched between edits on both sides
    //    so multi-word replacements become clean single Delete + Insert pairs.
    let mut expanded: Vec<DiffSpan> = Vec::with_capacity(merged.len());
    for i in 0..merged.len() {
        let prev_is_edit = i > 0 && !matches!(merged[i - 1], DiffSpan::Equal { .. });
        let next_is_edit = i + 1 < merged.len() && !matches!(merged[i + 1], DiffSpan::Equal { .. });
        if prev_is_edit && next_is_edit {
            if let DiffSpan::Equal {
                old_start,
                old_end,
                new_start,
                new_end,
            } = merged[i]
            {
                if old_text[old_start..old_end]
                    .chars()
                    .all(char::is_whitespace)
                {
                    expanded.push(DiffSpan::Delete { old_start, old_end });
                    expanded.push(DiffSpan::Insert { new_start, new_end });
                    continue;
                }
            }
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

/// Builds a `<w:p>` for an inserted paragraph from `new_doc_xml`, wrapping normal runs
/// in `<w:ins>` and marking `<w:pPr><w:rPr><w:ins .../></w:rPr></w:pPr>`, while keeping
/// `<m:oMath>`, `<w:drawing>`, `<w:sdt>`, and `<w:fldChar>` citation fields strictly outside `<w:ins>`.
fn build_inserted_paragraph_xml(
    new_doc_xml: &str,
    new_p: &ParagraphSpan,
    tb: &mut TrackChangeBuilder,
    author: &str,
    date_iso: &str,
    insertions: &mut usize,
) -> Result<String, ReviewError> {
    let para_xml = new_p.span.slice(new_doc_xml);
    let tpl = extract_para_style_template(para_xml);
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
    let mut hyperlink_start = 0usize;
    let mut complex_field_depth = 0usize;

    let mut run_start: Option<usize> = None;
    let mut run_has_protected = false;
    let mut run_fld_begin = false;
    let mut run_fld_end = false;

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
                if qn.as_ref() == b"w:p" {
                    p_depth += 1;
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qn.as_ref() == b"w:pPr" && protected_depth == 0 && del_depth == 0 && hyperlink_depth == 0 {
                    ppr_depth += 1;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if qn.as_ref() == b"w:del" && protected_depth == 0 && hyperlink_depth == 0 {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }

                if protected_depth > 0 {
                    if matches!(
                        qn.as_ref(),
                        b"m:oMath"
                            | b"m:oMathPara"
                            | b"w:drawing"
                            | b"w:sdt"
                            | b"w:fldSimple"
                            | b"mc:AlternateContent"
                    ) {
                        protected_depth += 1;
                    }
                    continue;
                }

                if hyperlink_depth > 0 {
                    if qn.as_ref() == b"w:hyperlink" {
                        hyperlink_depth += 1;
                    }
                    continue;
                }

                if run_start.is_none()
                    && matches!(
                        qn.as_ref(),
                        b"m:oMath"
                            | b"m:oMathPara"
                            | b"w:drawing"
                            | b"w:sdt"
                            | b"w:fldSimple"
                            | b"mc:AlternateContent"
                    )
                {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    protected_depth = 1;
                    protected_start = ev_start;
                    continue;
                }

                if run_start.is_none() && qn.as_ref() == b"w:hyperlink" {
                    if complex_field_depth > 0 {
                        protected_depth = 1;
                        protected_start = ev_start;
                    } else {
                        hyperlink_depth = 1;
                        hyperlink_start = ev_start;
                    }
                    continue;
                }

                if qn.as_ref() == b"w:r" && run_start.is_none() {
                    run_start = Some(ev_start);
                    run_has_protected = false;
                    run_fld_begin = false;
                    run_fld_end = false;
                    continue;
                }

                if run_start.is_some() {
                    match qn.as_ref() {
                        b"w:drawing" | b"w:pict" | b"w:object" | b"w:instrText" => {
                            run_has_protected = true;
                        }
                        b"w:fldChar" => {
                            run_has_protected = true;
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == b"w:fldCharType" {
                                    match a.value.as_ref() {
                                        b"begin" => run_fld_begin = true,
                                        b"end" => run_fld_end = true,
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
                if p_depth != 1
                    || ppr_depth > 0
                    || del_depth > 0
                    || protected_depth > 0
                    || hyperlink_depth > 0
                {
                    continue;
                }
                if run_start.is_some() {
                    match qn.as_ref() {
                        b"w:drawing" | b"w:pict" | b"w:object" => {
                            run_has_protected = true;
                        }
                        b"w:fldChar" => {
                            run_has_protected = true;
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == b"w:fldCharType" {
                                    match a.value.as_ref() {
                                        b"begin" => run_fld_begin = true,
                                        b"end" => run_fld_end = true,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                } else if matches!(
                    qn.as_ref(),
                    b"m:oMath"
                        | b"m:oMathPara"
                        | b"w:drawing"
                        | b"w:fldSimple"
                        | b"w:bookmarkStart"
                        | b"w:bookmarkEnd"
                ) {
                    flush_buf(&mut buffered_runs, &mut body, tb, insertions)?;
                    body.push_str(&para_xml[ev_start..ev_end]);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:p" {
                    p_depth = p_depth.saturating_sub(1);
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qn.as_ref() == b"w:pPr" && ppr_depth > 0 {
                    ppr_depth -= 1;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if qn.as_ref() == b"w:del" && del_depth > 0 {
                    del_depth -= 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if protected_depth > 0 {
                    if matches!(
                        qn.as_ref(),
                        b"m:oMath"
                            | b"m:oMathPara"
                            | b"w:drawing"
                            | b"w:sdt"
                            | b"w:fldSimple"
                            | b"mc:AlternateContent"
                    ) {
                        protected_depth -= 1;
                        if protected_depth == 0 {
                            body.push_str(&para_xml[protected_start..ev_end]);
                        }
                    }
                    continue;
                }
                if hyperlink_depth > 0 {
                    if qn.as_ref() == b"w:hyperlink" {
                        hyperlink_depth -= 1;
                        if hyperlink_depth == 0 {
                            buffered_runs.push_str(&para_xml[hyperlink_start..ev_end]);
                        }
                    }
                    continue;
                }
                if qn.as_ref() == b"w:r" {
                    if let Some(rs) = run_start.take() {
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
    Ok(format!("<w:p>{new_ppr}{body}</w:p>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accept::{accept_all_revisions, reject_revisions, RevisionFilter};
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
            r#"<w:p><w:r><w:t>The global Hadley cell weakens slowly.</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Model A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>0.12</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
        ));
        let new_doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Motivation overview</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>The global Hadley cell weakens rapidly.</w:t></w:r></w:p>"#,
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
            "The global Hadley cell weakens rapidly."
        );
        assert_eq!(idx.paragraphs[4].final_text, "0.18");
    }
}
