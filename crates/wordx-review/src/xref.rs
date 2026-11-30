use std::collections::{BTreeSet, HashMap, HashSet};

use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, FieldSpan, PatchSet, RunBuilder, escape_xml_attr, escape_xml_text,
    extract_editable_clusters, extract_para_style_template, space_preserve_attr,
};

use crate::{EditOptions, ReviewError, TrackChangeBuilder};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FigureScope {
    Main,
    ExtendedData,
    Supplementary,
}

impl FigureScope {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "main" | "" => Ok(Self::Main),
            "extended" | "extended_data" | "extended-data" | "ed" => Ok(Self::ExtendedData),
            "supplementary" | "supp" | "s" => Ok(Self::Supplementary),
            other => Err(ReviewError::Edit(format!(
                "unknown figure scope '{other}' (expected main|extended_data|supplementary)"
            ))),
        }
    }

    fn seq_identifier(self) -> &'static str {
        match self {
            FigureScope::Main => "Figure",
            FigureScope::ExtendedData => "ExtendedDataFigure",
            FigureScope::Supplementary => "SupplementaryFigure",
        }
    }

    fn bookmark_name(self, num: usize) -> String {
        match self {
            FigureScope::Main => format!("_RefWordxFig{num}"),
            FigureScope::ExtendedData => format!("_RefWordxEDFig{num}"),
            FigureScope::Supplementary => format!("_RefWordxSuppFig{num}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureBlock {
    pub number: usize,
    pub drawing_para: Option<usize>,
    pub caption_para: usize,
    pub span: ByteSpan,
    pub bookmark_name: Option<String>,
    pub seq_field_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenumberEdit {
    pub para_index: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DanglingRef {
    pub para_index: usize,
    pub text: String,
    pub missing_number: Option<usize>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureSyncReport {
    pub scope: FigureScope,
    pub figures_detected: usize,
    pub number_mapping: Vec<(usize, usize)>,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
    pub native_xrefs_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureReorderReport {
    pub scope: FigureScope,
    pub deleted: Vec<usize>,
    pub physical_order_before: Vec<usize>,
    pub sync: FigureSyncReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XrefEntry {
    pub kind: String,
    pub field_index: usize,
    pub para_index: Option<usize>,
    pub target: String,
    pub display_text: String,
    pub broken: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkXrefReport {
    pub scope: FigureScope,
    pub captions_linked: usize,
    pub prose_refs_linked: usize,
    pub bookmarks_created: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XrefSyncReport {
    pub seq_updated: usize,
    pub ref_updated: usize,
    pub broken_refs: Vec<DanglingRef>,
}

fn scope_of_prefix(extra_prefix: &str) -> FigureScope {
    let lower = extra_prefix.to_ascii_lowercase();
    if lower.contains("extended") {
        FigureScope::ExtendedData
    } else if lower.contains("supp") {
        FigureScope::Supplementary
    } else {
        FigureScope::Main
    }
}

/// Detects caption paragraphs (and adjacent drawing paragraphs) matching `scope` in document order.
pub fn detect_figure_blocks(
    _doc_xml: &str,
    index: &DocumentIndex,
    scope: FigureScope,
) -> Result<Vec<FigureBlock>, ReviewError> {
    let cap_re = Regex::new(
        r"(?i)^((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Figures?|Figs?\.?)\s+(\d+)(\s*(?:\||\.|:|—|–|-|$|\())?",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let mut blocks = Vec::new();
    let mut claimed_drawing_paras: HashSet<usize> = HashSet::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let trimmed = para.final_text.trim();
        let Some(caps) = cap_re.captures(trimmed) else {
            continue;
        };
        let detected_scope = scope_of_prefix(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
        if detected_scope != scope {
            continue;
        }
        let Ok(num) = caps.get(3).unwrap().as_str().parse::<usize>() else {
            continue;
        };

        // Distinguish real figure captions from body prose paragraphs that merely begin with "Figure 3 shows...":
        // accept if followed immediately by '|'/'.'/':'/delimiter, OR if a SEQ field is in this paragraph,
        // OR if an adjacent empty drawing paragraph exists cleanly.
        let has_cap_punct = caps
            .get(4)
            .is_some_and(|m| !m.as_str().trim().is_empty() || m.end() == trimmed.len());
        let seq_field = index.fields.iter().find(|f| {
            f.para_idx == Some(p_idx)
                && f.balanced
                && parse_seq_identifier(&f.instr_text)
                    .is_some_and(|id| id.eq_ignore_ascii_case(scope.seq_identifier()))
        });

        let adj_prev = if p_idx > 0
            && !claimed_drawing_paras.contains(&(p_idx - 1))
            && index.paragraphs[p_idx - 1].has_drawings
            && index.paragraphs[p_idx - 1].final_text.trim().is_empty()
            && !index.paragraphs[p_idx - 1].in_table
        {
            Some(p_idx - 1)
        } else {
            None
        };

        let adj_next = if adj_prev.is_none()
            && p_idx + 1 < index.paragraphs.len()
            && !claimed_drawing_paras.contains(&(p_idx + 1))
            && index.paragraphs[p_idx + 1].has_drawings
            && index.paragraphs[p_idx + 1].final_text.trim().is_empty()
            && !index.paragraphs[p_idx + 1].in_table
        {
            Some(p_idx + 1)
        } else {
            None
        };

        let drawing_para = adj_prev.or(adj_next);
        if !has_cap_punct && seq_field.is_none() && drawing_para.is_none() {
            continue;
        }

        if let Some(dp) = drawing_para {
            claimed_drawing_paras.insert(dp);
        }

        let span = match drawing_para {
            Some(dp) => {
                let d_span = index.paragraphs[dp].span;
                ByteSpan {
                    start: d_span.start.min(para.span.start),
                    end: d_span.end.max(para.span.end),
                }
            }
            None => para.span,
        };

        let bookmark_name = index
            .bookmarks
            .iter()
            .find(|b| b.para_idx == Some(p_idx) && !b.name.starts_with("_GoBack"))
            .map(|b| b.name.clone());

        blocks.push(FigureBlock {
            number: num,
            drawing_para,
            caption_para: p_idx,
            span,
            bookmark_name,
            seq_field_idx: seq_field.map(|f| f.index),
        });
    }

    Ok(blocks)
}

/// Automatically computes `old_num -> 1..=N` from current figure order in the document and
/// performs a single-pass collision-free rewrite across all captions, single mentions (`Fig. 7a`),
/// compound ranges (`Figs. 2–5`), lists (`Figs. 2, 4, and 7`), and native `SEQ`/`REF` fields.
pub fn sync_figures_auto(
    doc_xml: &str,
    scope: FigureScope,
    opts: &EditOptions,
) -> Result<(String, FigureSyncReport), ReviewError> {
    let (after_native, native_rep) = sync_native_xrefs(doc_xml)?;
    let working_xml = if native_rep.seq_updated + native_rep.ref_updated > 0 {
        after_native
    } else {
        doc_xml.to_string()
    };

    let index = DocumentIndex::parse(&working_xml)?;
    let blocks = detect_figure_blocks(&working_xml, &index, scope)?;

    let mut id_map: HashMap<usize, usize> = HashMap::new();
    let mut mapping_pairs = Vec::with_capacity(blocks.len());
    for (i, blk) in blocks.iter().enumerate() {
        let new_num = i + 1;
        id_map.insert(blk.number, new_num);
        mapping_pairs.push((blk.number, new_num));
    }

    if blocks.is_empty() {
        return Ok((
            working_xml,
            FigureSyncReport {
                scope,
                figures_detected: 0,
                number_mapping: mapping_pairs,
                replacements: 0,
                paragraphs_modified: 0,
                changes: Vec::new(),
                dangling_refs: native_rep.broken_refs,
                native_xrefs_updated: native_rep.seq_updated + native_rep.ref_updated,
            },
        ));
    }

    let ref_re = Regex::new(
        r"\b((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Figures?|Figs?\.?)(\s+)(\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?(?:\s*(?:[–-]|,|and|&)\s*(?:and\s+)?\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)*)\b",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let mut tb = TrackChangeBuilder::new(
        &opts.author,
        opts.resolved_date(),
        index.revision_stats.max_id,
    );
    let mut patches = PatchSet::new();
    let mut changes = Vec::new();
    let mut dangling_refs = native_rep.broken_refs;
    let mut modified_paras = BTreeSet::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let style = extract_para_style_template(para.span.slice(&working_xml));
        let clusters = extract_editable_clusters(&working_xml, para.span)?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();

            for caps in ref_re.captures_iter(hay) {
                let full = caps.get(0).unwrap();
                let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                if scope_of_prefix(extra_prefix) != scope {
                    continue;
                }
                let fig_word = caps.get(2).unwrap().as_str();
                let space = caps.get(3).unwrap().as_str();
                let num_expr = caps.get(4).unwrap().as_str();

                if let Some(new_expr) =
                    rewrite_number_expr(num_expr, &id_map, p_idx, full.as_str(), &mut dangling_refs)
                {
                    let adjusted_word = adjust_fig_word_plurality(fig_word, &new_expr);
                    let replacement = format!("{extra_prefix}{adjusted_word}{space}{new_expr}");
                    if replacement != full.as_str() {
                        local_edits.push((
                            full.start(),
                            full.end(),
                            full.as_str().to_string(),
                            replacement,
                        ));
                    }
                }
            }

            if local_edits.is_empty() {
                continue;
            }

            for (_, _, before, after) in &local_edits {
                changes.push(RenumberEdit {
                    para_index: p_idx,
                    before: before.clone(),
                    after: after.clone(),
                });
                modified_paras.insert(p_idx);
            }

            let cluster_span = ByteSpan {
                start: cluster.runs.first().unwrap().run_span.start,
                end: cluster.runs.last().unwrap().run_span.end,
            };
            let base_rpr = cluster
                .runs
                .first()
                .and_then(|r| r.rpr_xml.clone())
                .unwrap_or_else(|| RunBuilder::from_style("", &style.run_style).build_rpr_xml());

            let replacement_xml = if opts.track_changes {
                let mut xml = String::new();
                let mut c = 0usize;
                for (s, e, before, after) in &local_edits {
                    if *s > c {
                        let seg = &hay[c..*s];
                        xml.push_str(&format!(
                            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                            space_preserve_attr(seg),
                            escape_xml_text(seg)
                        ));
                    }
                    if cluster.ins_wrapper.is_some() {
                        xml.push_str("</w:ins>");
                    }
                    let del_run = format!(
                        "<w:r>{base_rpr}<w:delText{}>{}</w:delText></w:r>",
                        space_preserve_attr(before),
                        escape_xml_text(before)
                    );
                    xml.push_str(&tb.wrap_deletion(&del_run)?);
                    let ins_run = format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(after),
                        escape_xml_text(after)
                    );
                    xml.push_str(&tb.wrap_insertion(&ins_run)?);
                    if let Some(ref ins) = cluster.ins_wrapper {
                        xml.push_str(&ins.open_tag);
                    }
                    c = *e;
                }
                if c < hay.len() {
                    let tail = &hay[c..];
                    xml.push_str(&format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(tail),
                        escape_xml_text(tail)
                    ));
                }
                xml
            } else {
                let mut new_text = String::with_capacity(hay.len());
                let mut cursor = 0usize;
                for (s, e, _, after) in &local_edits {
                    new_text.push_str(&hay[cursor..*s]);
                    new_text.push_str(after);
                    cursor = *e;
                }
                new_text.push_str(&hay[cursor..]);
                format!(
                    "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                    space_preserve_attr(&new_text),
                    escape_xml_text(&new_text)
                )
            };

            patches.replace(cluster_span, replacement_xml);
        }
    }

    let final_xml = if changes.is_empty() {
        working_xml
    } else {
        patches.apply(&working_xml)?
    };

    let report = FigureSyncReport {
        scope,
        figures_detected: blocks.len(),
        number_mapping: mapping_pairs,
        replacements: changes.len(),
        paragraphs_modified: modified_paras.len(),
        changes,
        dangling_refs,
        native_xrefs_updated: native_rep.seq_updated + native_rep.ref_updated,
    };

    Ok((final_xml, report))
}

fn rewrite_number_expr(
    expr: &str,
    id_map: &HashMap<usize, usize>,
    para_index: usize,
    full_match: &str,
    dangling: &mut Vec<DanglingRef>,
) -> Option<String> {
    // Check if single reference with optional panel letters like `7`, `7a`, `7a–c`
    let single_re = Regex::new(r"^(\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?$").ok()?;
    if let Some(caps) = single_re.captures(expr.trim()) {
        let old_n = caps.get(1)?.as_str().parse::<usize>().ok()?;
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        return match id_map.get(&old_n) {
            Some(&new_n) => Some(format!("{new_n}{suffix}")),
            None => {
                dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_n),
                    reason: format!("figure {old_n} no longer exists in document"),
                });
                None
            }
        };
    }

    // Compound expression: e.g. `2–5`, `2, 4, and 7`, `3 and 5`
    let token_re = Regex::new(r"(\d+)\s*[–-]\s*(\d+)|(\d+)").ok()?;
    let mut expanded = Vec::new();
    for caps in token_re.captures_iter(expr) {
        if let (Some(a), Some(b)) = (caps.get(1), caps.get(2)) {
            let start = a.as_str().parse::<usize>().ok()?;
            let end = b.as_str().parse::<usize>().ok()?;
            if start <= end && end - start <= 100 {
                for n in start..=end {
                    expanded.push(n);
                }
            } else {
                expanded.push(start);
                expanded.push(end);
            }
        } else if let Some(n_m) = caps.get(3) {
            expanded.push(n_m.as_str().parse::<usize>().ok()?);
        }
    }

    let mut mapped = Vec::new();
    for old_n in expanded {
        match id_map.get(&old_n) {
            Some(&new_n) => mapped.push(new_n),
            None => dangling.push(DanglingRef {
                para_index,
                text: full_match.to_string(),
                missing_number: Some(old_n),
                reason: format!("figure {old_n} inside '{full_match}' was deleted"),
            }),
        }
    }

    if mapped.is_empty() {
        return None;
    }

    mapped.sort_unstable();
    mapped.dedup();
    Some(format_compressed_numbers(&mapped))
}

fn format_compressed_numbers(nums: &[usize]) -> String {
    if nums.len() == 1 {
        return nums[0].to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < nums.len() {
        let start = nums[i];
        let mut end = start;
        while i + 1 < nums.len() && nums[i + 1] == end + 1 {
            i += 1;
            end = nums[i];
        }
        if end > start {
            parts.push(format!("{start}–{end}"));
        } else {
            parts.push(start.to_string());
        }
        i += 1;
    }

    match parts.len() {
        1 => parts[0].clone(),
        2 => format!("{} and {}", parts[0], parts[1]),
        _ => {
            let last = parts.pop().unwrap();
            format!("{}, and {last}", parts.join(", "))
        }
    }
}

fn adjust_fig_word_plurality(word: &str, new_expr: &str) -> String {
    let is_single = new_expr.chars().all(|c| c.is_ascii_digit());
    if is_single {
        match word {
            "Figs." => "Fig.".to_string(),
            "Figs" => "Fig".to_string(),
            "Figures" => "Figure".to_string(),
            "figs." => "fig.".to_string(),
            "figs" => "fig".to_string(),
            "figures" => "figure".to_string(),
            _ => word.to_string(),
        }
    } else {
        word.to_string()
    }
}

/// Physically deletes and/or reorders figure+caption blocks in `doc_xml`,
/// then runs [`sync_figures_auto`] so captions and all prose references renumber cleanly to `1..=K`.
pub fn reorder_figures(
    doc_xml: &str,
    scope: FigureScope,
    new_order: Option<&[usize]>,
    delete_nums: &[usize],
    opts: &EditOptions,
) -> Result<(String, FigureReorderReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_figure_blocks(doc_xml, &index, scope)?;
    if blocks.is_empty() {
        return Err(ReviewError::Edit(format!(
            "no {:?} figure blocks detected in document",
            scope
        )));
    }

    let physical_before: Vec<usize> = blocks.iter().map(|b| b.number).collect();
    let block_map: HashMap<usize, &FigureBlock> =
        blocks.iter().map(|b| (b.number, b)).collect();
    let delete_set: HashSet<usize> = delete_nums.iter().copied().collect();

    for &d in &delete_set {
        if !block_map.contains_key(&d) {
            return Err(ReviewError::Edit(format!(
                "cannot delete figure {d}: not found among detected {:?} figures ({physical_before:?})",
                scope
            )));
        }
    }

    let surviving_slots: Vec<&FigureBlock> = blocks
        .iter()
        .filter(|b| !delete_set.contains(&b.number))
        .collect();
    let surviving_set: HashSet<usize> = surviving_slots.iter().map(|b| b.number).collect();

    let desired_order: Vec<usize> = if let Some(ord) = new_order {
        let mut seen = HashSet::new();
        for &n in ord {
            if !surviving_set.contains(&n) {
                return Err(ReviewError::Edit(format!(
                    "figure {n} in --order is either missing or listed in --delete"
                )));
            }
            if !seen.insert(n) {
                return Err(ReviewError::Edit(format!(
                    "duplicate figure {n} in --order"
                )));
            }
        }
        if ord.len() != surviving_slots.len() {
            let missing: Vec<usize> = surviving_slots
                .iter()
                .map(|b| b.number)
                .filter(|n| !seen.contains(n))
                .collect();
            return Err(ReviewError::Edit(format!(
                "--order must specify all surviving figures exactly once (missing {missing:?})"
            )));
        }
        ord.to_vec()
    } else {
        surviving_slots.iter().map(|b| b.number).collect()
    };

    let mut patches = PatchSet::new();
    for &d in &delete_set {
        patches.delete(block_map[&d].span);
    }
    for (slot, &target_num) in surviving_slots.iter().zip(desired_order.iter()) {
        if slot.number != target_num {
            let src_xml = block_map[&target_num].span.slice(doc_xml);
            patches.replace(slot.span, src_xml);
        }
    }

    let reordered_xml = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    let (synced_xml, mut sync_rep) = sync_figures_auto(&reordered_xml, scope, opts)?;

    // Also inspect for dangling refs specifically targeting deleted figures in original mapping context
    // (`sync_figures_auto` only checks numbers missing from `id_map`; if old figure 4 was deleted and
    // remaining figures were 1..=9 without 10, say Fig. 4 wasn't deleted by old_num — WAIT!
    // Look carefully: if doc had Fig. 1..10 and we deleted Fig. 4, the remaining numbers in reordered_xml
    // are [1, 7, 2, 3, 5, 6, 8, 9, 10]! So 4 IS missing from id_map!
    // What if someone deletes the LAST figure (Fig. 10)? 10 IS missing from id_map -> caught automatically!
    // What if old Fig. 4 had a ref AND we deleted it, no collision happens!).
    let _ = &mut sync_rep;

    Ok((
        synced_xml,
        FigureReorderReport {
            scope,
            deleted: delete_nums.to_vec(),
            physical_order_before: physical_before,
            sync: sync_rep,
        },
    ))
}

/// Upgrades plain-text captions (`Fig. N`) into Word native bookmarks + `SEQ` fields,
/// and upgrades single prose references into clickable `REF _RefWordxFigN \h` fields.
pub fn link_figure_xrefs(
    doc_xml: &str,
    scope: FigureScope,
) -> Result<(String, LinkXrefReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_figure_blocks(doc_xml, &index, scope)?;
    if blocks.is_empty() {
        return Ok((
            doc_xml.to_string(),
            LinkXrefReport {
                scope,
                captions_linked: 0,
                prose_refs_linked: 0,
                bookmarks_created: Vec::new(),
            },
        ));
    }

    let mut next_bm_id = index
        .bookmarks
        .iter()
        .filter_map(|b| b.id.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1;

    let seq_id = scope.seq_identifier();
    let mut fig_to_bm: HashMap<usize, String> = HashMap::new();
    let mut caption_para_set: HashSet<usize> = HashSet::new();
    for b in &blocks {
        caption_para_set.insert(b.caption_para);
        let bm = b
            .bookmark_name
            .clone()
            .unwrap_or_else(|| scope.bookmark_name(b.number));
        fig_to_bm.insert(b.number, bm);
    }

    let cap_prefix_re = Regex::new(
        r"^((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Figures?|Figs?\.?)(\s+)(\d+)\b",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let prose_single_re = Regex::new(
        r"\b((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Figures?|Figs?\.?)(\s+)(\d+)\b",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let mut patches = PatchSet::new();
    let mut captions_linked = 0usize;
    let mut prose_refs_linked = 0usize;
    let mut bookmarks_created = Vec::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters(doc_xml, para.span)?;

        if caption_para_set.contains(&p_idx) {
            let blk = blocks.iter().find(|b| b.caption_para == p_idx).unwrap();
            if blk.seq_field_idx.is_some() {
                continue;
            }
            if let Some(first_cluster) = clusters.first() {
                if first_cluster.runs.is_empty() {
                    continue;
                }
                let hay = &first_cluster.combined_text;
                let trimmed_lead = hay.len() - hay.trim_start().len();
                if let Some(caps) = cap_prefix_re.captures(&hay[trimmed_lead..]) {
                    let m_full = caps.get(0).unwrap();
                    let abs_start = trimmed_lead + m_full.start();
                    let abs_end = trimmed_lead + m_full.end();
                    let prefix_with_space = &hay[trimmed_lead..trimmed_lead + caps.get(3).unwrap().end()];
                    let num_str = caps.get(4).unwrap().as_str();

                    let bm_name = fig_to_bm[&blk.number].clone();
                    let bm_id = next_bm_id;
                    next_bm_id += 1;
                    bookmarks_created.push(bm_name.clone());
                    captions_linked += 1;

                    let base_rpr = first_cluster
                        .runs
                        .first()
                        .and_then(|r| r.rpr_xml.clone())
                        .unwrap_or_else(|| {
                            RunBuilder::from_style("", &style.run_style).build_rpr_xml()
                        });

                    let seq_field = build_complex_field(
                        &base_rpr,
                        &format!(" SEQ {seq_id} \\* ARABIC "),
                        num_str,
                    );
                    let lead_txt = &hay[..abs_start];
                    let tail_txt = &hay[abs_end..];

                    let mut xml = String::new();
                    if !lead_txt.is_empty() {
                        xml.push_str(&format!(
                            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                            space_preserve_attr(lead_txt),
                            escape_xml_text(lead_txt)
                        ));
                    }
                    if first_cluster.ins_wrapper.is_some() {
                        xml.push_str("</w:ins>");
                    }
                    xml.push_str(&format!(
                        r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>"#,
                        escape_xml_attr(&bm_name)
                    ));
                    xml.push_str(&format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(prefix_with_space),
                        escape_xml_text(prefix_with_space)
                    ));
                    xml.push_str(&seq_field);
                    xml.push_str(&format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>"#));
                    if let Some(ref ins) = first_cluster.ins_wrapper {
                        xml.push_str(&ins.open_tag);
                    }
                    if !tail_txt.is_empty() {
                        xml.push_str(&format!(
                            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                            space_preserve_attr(tail_txt),
                            escape_xml_text(tail_txt)
                        ));
                    }

                    let cluster_span = ByteSpan {
                        start: first_cluster.runs.first().unwrap().run_span.start,
                        end: first_cluster.runs.last().unwrap().run_span.end,
                    };
                    patches.replace(cluster_span, xml);
                }
            }
            continue;
        }

        // Prose mentions: replace matching single figure references with native REF fields
        let compound_after_re = Regex::new(r"^\s*(?:[–-]|,|and\b|&)\s*\d")
            .map_err(|e| ReviewError::Edit(e.to_string()))?;
        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_matches: Vec<(usize, usize, String, usize)> = Vec::new();
            for caps in prose_single_re.captures_iter(hay) {
                let full = caps.get(0).unwrap();
                let extra = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                if scope_of_prefix(extra) != scope {
                    continue;
                }
                // Avoid rewriting ranges like `Figs. 2–5` or `Figs. 1 and 2` (leave for sync_figures_auto)
                let after_slice = &hay[full.end()..];
                if compound_after_re.is_match(after_slice) {
                    continue;
                }
                let Ok(n) = caps.get(4).unwrap().as_str().parse::<usize>() else {
                    continue;
                };
                if !fig_to_bm.contains_key(&n) {
                    continue;
                }
                local_matches.push((full.start(), full.end(), full.as_str().to_string(), n));
            }
            if local_matches.is_empty() {
                continue;
            }

            let base_rpr = cluster
                .runs
                .first()
                .and_then(|r| r.rpr_xml.clone())
                .unwrap_or_else(|| RunBuilder::from_style("", &style.run_style).build_rpr_xml());

            let mut xml = String::new();
            let mut cursor = 0usize;
            for (s, e, matched, num) in &local_matches {
                if *s > cursor {
                    let seg = &hay[cursor..*s];
                    xml.push_str(&format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(seg),
                        escape_xml_text(seg)
                    ));
                }
                if cluster.ins_wrapper.is_some() {
                    xml.push_str("</w:ins>");
                }
                let bm = &fig_to_bm[num];
                let ref_field =
                    build_complex_field(&base_rpr, &format!(" REF {bm} \\h "), matched);
                xml.push_str(&ref_field);
                if let Some(ref ins) = cluster.ins_wrapper {
                    xml.push_str(&ins.open_tag);
                }
                cursor = *e;
                prose_refs_linked += 1;
            }
            if cursor < hay.len() {
                let tail = &hay[cursor..];
                xml.push_str(&format!(
                    "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                    space_preserve_attr(tail),
                    escape_xml_text(tail)
                ));
            }

            let cluster_span = ByteSpan {
                start: cluster.runs.first().unwrap().run_span.start,
                end: cluster.runs.last().unwrap().run_span.end,
            };
            patches.replace(cluster_span, xml);
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        LinkXrefReport {
            scope,
            captions_linked,
            prose_refs_linked,
            bookmarks_created,
        },
    ))
}

fn build_complex_field(rpr_xml: &str, instr: &str, display: &str) -> String {
    format!(
        "<w:r>{rpr}<w:fldChar w:fldCharType=\"begin\"/></w:r>\
         <w:r>{rpr}<w:instrText xml:space=\"preserve\">{instr}</w:instrText></w:r>\
         <w:r>{rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>\
         <w:r>{rpr}<w:t{sp}>{disp}</w:t></w:r>\
         <w:r>{rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>",
        rpr = rpr_xml,
        instr = escape_xml_text(instr),
        sp = space_preserve_attr(display),
        disp = escape_xml_text(display),
    )
}

/// Lists all native `SEQ`, `REF`, and `PAGEREF` fields plus broken bookmark detection.
pub fn list_xrefs(index: &DocumentIndex) -> Vec<XrefEntry> {
    let bm_names: HashSet<&str> = index.bookmarks.iter().map(|b| b.name.as_str()).collect();
    let mut out = Vec::new();
    for f in &index.fields {
        if let Some(seq_id) = parse_seq_identifier(&f.instr_text) {
            out.push(XrefEntry {
                kind: "SEQ".to_string(),
                field_index: f.index,
                para_index: f.para_idx,
                target: seq_id,
                display_text: f.display_text.trim().to_string(),
                broken: false,
            });
        } else if let Some((kind, target)) = parse_ref_target(&f.instr_text) {
            let broken = !bm_names.contains(target.as_str());
            out.push(XrefEntry {
                kind,
                field_index: f.index,
                para_index: f.para_idx,
                target,
                display_text: f.display_text.trim().to_string(),
                broken,
            });
        }
    }
    out
}

/// Recomputes cached display runs for all native `SEQ` fields (`1..N` in document order)
/// and updates every `REF <bookmark>` field's cached label/number (reporting broken bookmarks).
pub fn sync_native_xrefs(doc_xml: &str) -> Result<(String, XrefSyncReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let mut seq_counters: HashMap<String, usize> = HashMap::new();
    let mut seq_new_numbers: HashMap<usize, usize> = HashMap::new();

    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if let Some(seq_id) = parse_seq_identifier(&f.instr_text) {
            let c = seq_counters.entry(seq_id).or_insert(0);
            *c += 1;
            seq_new_numbers.insert(f.index, *c);
        }
    }

    // Resolve each bookmark name -> its updated number (either from a SEQ inside the bookmark
    // or from the bookmark paragraph's leading label/number).
    let mut bm_to_num: HashMap<String, usize> = HashMap::new();
    let lead_num_re = Regex::new(r"(\d+)").unwrap();
    for bm in &index.bookmarks {
        let mut resolved = None;
        for f in &index.fields {
            if let Some(&new_n) = seq_new_numbers.get(&f.index) {
                if let Some(end_sp) = bm.end_span {
                    if f.full_span.start >= bm.start_span.start && f.full_span.end <= end_sp.end {
                        resolved = Some(new_n);
                        break;
                    }
                } else if f.para_idx == bm.para_idx {
                    resolved = Some(new_n);
                    break;
                }
            }
        }
        if resolved.is_none() {
            if let Some(p_idx) = bm.para_idx {
                if let Some(p) = index.paragraphs.get(p_idx) {
                    if let Some(m) = lead_num_re.find(&p.final_text) {
                        resolved = m.as_str().parse::<usize>().ok();
                    }
                }
            }
        }
        if let Some(n) = resolved {
            bm_to_num.insert(bm.name.clone(), n);
        }
    }

    let mut patches = PatchSet::new();
    let mut seq_updated = 0usize;
    let mut ref_updated = 0usize;
    let mut broken_refs = Vec::new();

    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if let Some(&new_n) = seq_new_numbers.get(&f.index) {
            let new_disp = new_n.to_string();
            if f.display_text.trim() != new_disp {
                if let Some(rep_xml) = build_field_display_replacement(doc_xml, f, &new_disp) {
                    patches.replace(rep_xml.0, rep_xml.1);
                    seq_updated += 1;
                }
            }
        } else if let Some((kind, target)) = parse_ref_target(&f.instr_text) {
            if kind == "REF" {
                match bm_to_num.get(&target) {
                    Some(&new_n) => {
                        let new_disp = replace_last_number(&f.display_text, new_n);
                        if new_disp != f.display_text {
                            if let Some((span, xml)) =
                                build_field_display_replacement(doc_xml, f, &new_disp)
                            {
                                patches.replace(span, xml);
                                ref_updated += 1;
                            }
                        }
                    }
                    None => {
                        broken_refs.push(DanglingRef {
                            para_index: f.para_idx.unwrap_or(0),
                            text: f.display_text.trim().to_string(),
                            missing_number: None,
                            reason: format!("bookmark '{target}' no longer exists"),
                        });
                    }
                }
            }
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        XrefSyncReport {
            seq_updated,
            ref_updated,
            broken_refs,
        },
    ))
}

fn build_field_display_replacement(
    doc_xml: &str,
    field: &FieldSpan,
    new_display: &str,
) -> Option<(ByteSpan, String)> {
    let sep = field.separate_run_span?;
    let end = field.end_run_span?;
    if sep.end > end.start {
        return None;
    }
    let old_slice = &doc_xml[sep.end..end.start];
    let rpr = old_slice
        .find("<w:rPr>")
        .and_then(|s| old_slice[s..].find("</w:rPr>").map(|e| &old_slice[s..s + e + 8]))
        .unwrap_or("");
    let run_xml = format!(
        "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
        space_preserve_attr(new_display),
        escape_xml_text(new_display)
    );
    Some((
        ByteSpan {
            start: sep.end,
            end: end.start,
        },
        run_xml,
    ))
}

fn replace_last_number(display: &str, new_n: usize) -> String {
    let re = Regex::new(r"\d+").unwrap();
    if let Some(m) = re.find_iter(display).last() {
        format!("{}{new_n}{}", &display[..m.start()], &display[m.end()..])
    } else {
        new_n.to_string()
    }
}

fn parse_seq_identifier(instr: &str) -> Option<String> {
    let trimmed = instr.trim();
    let rest = trimmed
        .strip_prefix("SEQ ")
        .or_else(|| trimmed.strip_prefix("seq "))?;
    let id = rest.split_whitespace().next()?.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn parse_ref_target(instr: &str) -> Option<(String, String)> {
    let trimmed = instr.trim();
    if let Some(rest) = trimmed.strip_prefix("REF ").or_else(|| trimmed.strip_prefix("ref ")) {
        let target = rest.split_whitespace().next()?.trim();
        if !target.is_empty() {
            return Some(("REF".to_string(), target.to_string()));
        }
    } else if let Some(rest) = trimmed
        .strip_prefix("PAGEREF ")
        .or_else(|| trimmed.strip_prefix("pageref "))
    {
        let target = rest.split_whitespace().next()?.trim();
        if !target.is_empty() {
            return Some(("PAGEREF".to_string(), target.to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RichMode;
    use wordx_span::verify_well_formed_xml;

    fn default_opts(track: bool) -> EditOptions {
        EditOptions {
            track_changes: track,
            author: "Tester".into(),
            date_iso: Some("2026-11-30T00:00:00Z".into()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
        }
    }

    fn ten_figure_doc() -> String {
        let mut body = String::new();
        body.push_str(
            r#"<w:p><w:r><w:t>Results show trends in Fig. 7a, Figs. 2–5, and Figs. 3, 4, and 7, while Extended Data Fig. 2 stays separate.</w:t></w:r></w:p>"#,
        );
        for n in 1..=10 {
            body.push_str(&format!(
                r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. {n} | Panel {n} description.</w:t></w:r></w:p>"#
            ));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}<w:sectPr/></w:body></w:document>"#
        )
    }

    #[test]
    fn reorders_and_deletes_ten_figures_with_compound_ranges_and_dangling_detection() {
        let doc = ten_figure_doc();
        let (out, rep) = reorder_figures(
            &doc,
            FigureScope::Main,
            Some(&[1, 7, 2, 3, 5, 6, 8, 9, 10]),
            &[4],
            &default_opts(true),
        )
        .unwrap();

        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.deleted, vec![4]);
        assert_eq!(rep.sync.figures_detected, 9);
        // Old 7 moved to slot 2; old 2->3, 3->4, 5->5, 6->6, 8->7, 9->8, 10->9
        let idx_out = DocumentIndex::parse(&out).unwrap();
        let p0 = &idx_out.paragraphs[0].final_text;
        assert!(p0.contains("Fig. 2a"), "got: {p0}");
        // Old 2–5 -> {2->3, 3->4, 4->deleted, 5->5} -> "3–5"
        assert!(p0.contains("Figs. 3–5"), "got: {p0}");
        // Old 3, 4, and 7 -> {3->4, 4->deleted, 7->2} -> sorted [2, 4] -> "2 and 4"
        assert!(p0.contains("Figs. 2 and 4"), "got: {p0}");
        // Extended Data Fig. 2 untouched!
        assert!(p0.contains("Extended Data Fig. 2"), "got: {p0}");
        // Deleted Fig. 4 reported cleanly in dangling_refs
        assert!(!rep.sync.dangling_refs.is_empty());
        assert!(rep
            .sync
            .dangling_refs
            .iter()
            .any(|d| d.missing_number == Some(4)));
        // Caption in slot 2 should now be Fig. 2 | Panel 7 description
        let caps: Vec<&str> = idx_out
            .paragraphs
            .iter()
            .filter(|p| p.final_text.contains("description."))
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(caps.len(), 9);
        assert!(caps[1].starts_with("Fig. 2 | Panel 7 description."));
    }

    #[test]
    fn links_seq_ref_xrefs_and_syncs_after_deletion() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Compare Fig. 1 and Fig. 2 here.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 1 | First.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 2 | Second.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let (linked, link_rep) = link_figure_xrefs(doc, FigureScope::Main).unwrap();
        assert_eq!(link_rep.captions_linked, 2);
        assert_eq!(link_rep.prose_refs_linked, 2);
        verify_well_formed_xml(&linked).unwrap();

        let idx = DocumentIndex::parse(&linked).unwrap();
        let xrefs = list_xrefs(&idx);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "SEQ").count(), 2);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "REF").count(), 2);
        assert!(xrefs.iter().all(|x| !x.broken));

        // Now delete Fig. 1 physically -> Fig. 2 becomes SEQ=1, REF to Fig. 1 is flagged broken, REF to Fig. 2 updates to "Fig. 1"!
        let (reordered, rrep) =
            reorder_figures(&linked, FigureScope::Main, None, &[1], &default_opts(false)).unwrap();
        verify_well_formed_xml(&reordered).unwrap();
        let idx2 = DocumentIndex::parse(&reordered).unwrap();
        let p0 = &idx2.paragraphs[0].final_text;
        assert!(p0.contains("Fig. 1"), "got p0={p0}");
        assert!(rrep
            .sync
            .dangling_refs
            .iter()
            .any(|d| d.reason.contains("_RefWordxFig1")));
    }
}
