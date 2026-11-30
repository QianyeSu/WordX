use std::collections::{BTreeSet, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, FieldSpan, PatchSet, RunBuilder, escape_xml_attr,
    escape_xml_text, extract_editable_clusters, extract_para_style_template, space_preserve_attr,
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
            let base_rpr = cluster_base_rpr(&cluster, &style.run_style);
            let replacement_xml = build_cluster_edit_replacement(
                &cluster,
                &base_rpr,
                &local_edits,
                opts.track_changes,
                &mut tb,
            )?;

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

    let items: Vec<(usize, ByteSpan)> = blocks.iter().map(|b| (b.number, b.span)).collect();
    let (reordered_xml, physical_before) =
        apply_block_reorder(doc_xml, "figure", &items, new_order, delete_nums)?;

    let (synced_xml, sync_rep) = sync_figures_auto(&reordered_xml, scope, opts)?;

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
/// and upgrades single prose references (splitting subpanels like `Fig. 1a` -> `[REF ...]a`)
/// into clickable `REF _RefWordxFigN \h` fields.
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

    let mut next_bm_id = next_bookmark_id(&index);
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
        r"\b((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Figures?|Figs?\.?)(\s+)(\d+)",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let compound_after_re = Regex::new(
        r"^(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*(?:[–-]|,|and\b|&)\s*(?:and\s+)?\d",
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
                    let prefix_with_space =
                        &hay[trimmed_lead..trimmed_lead + caps.get(3).unwrap().end()];
                    let num_str = caps.get(4).unwrap().as_str();

                    let bm_name = fig_to_bm[&blk.number].clone();
                    let bm_id = next_bm_id;
                    next_bm_id += 1;
                    bookmarks_created.push(bm_name.clone());
                    captions_linked += 1;

                    let base_rpr = cluster_base_rpr(first_cluster, &style.run_style);
                    let xml = build_caption_seq_cluster_xml(
                        first_cluster,
                        &base_rpr,
                        abs_start,
                        abs_end,
                        prefix_with_space,
                        seq_id,
                        num_str,
                        "",
                        bm_id,
                        &bm_name,
                    );
                    let cluster_span = cluster_byte_span(first_cluster);
                    patches.replace(cluster_span, xml);
                }
            }
            continue;
        }

        // Prose mentions: replace matching single figure references with native REF fields
        // (splitting `Fig. 1a` into `[REF _RefWordxFig1 \h]a`, while skipping `Figs. 2–5` and `Figs. 2, 4, and 7`).
        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_matches: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in prose_single_re.captures_iter(hay) {
                let full = caps.get(0).unwrap();
                let extra = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                if scope_of_prefix(extra) != scope {
                    continue;
                }
                let after_slice = &hay[full.end()..];
                if compound_after_re.is_match(after_slice) {
                    continue;
                }
                let Ok(n) = caps.get(4).unwrap().as_str().parse::<usize>() else {
                    continue;
                };
                let Some(bm) = fig_to_bm.get(&n) else {
                    continue;
                };
                local_matches.push((
                    full.start(),
                    full.end(),
                    full.as_str().to_string(),
                    bm.clone(),
                ));
            }
            if local_matches.is_empty() {
                continue;
            }

            let base_rpr = cluster_base_rpr(&cluster, &style.run_style);
            let xml = build_linked_prose_cluster_xml(&cluster, &base_rpr, &local_matches);
            prose_refs_linked += local_matches.len();
            patches.replace(cluster_byte_span(&cluster), xml);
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

    // Resolve each bookmark name -> its updated number (either from a SEQ inside the bookmark,
    // an `<m:eqArr>` `#(n)` equation inside the bookmark paragraph, or leading label/number).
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
                    if p.has_math {
                        if let Some((eq_n, _)) = find_eq_arr_number(doc_xml, p.span) {
                            resolved = Some(eq_n);
                        }
                    }
                    if resolved.is_none() {
                        if let Some(m) = lead_num_re.find(&p.final_text) {
                            resolved = m.as_str().parse::<usize>().ok();
                        }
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

// ---------------------------------------------------------------------------
// Shared cluster/reorder helpers
// ---------------------------------------------------------------------------

fn next_bookmark_id(index: &DocumentIndex) -> u64 {
    index
        .bookmarks
        .iter()
        .filter_map(|b| b.id.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

fn cluster_byte_span(cluster: &EditableCluster) -> ByteSpan {
    ByteSpan {
        start: cluster.runs.first().unwrap().run_span.start,
        end: cluster.runs.last().unwrap().run_span.end,
    }
}

fn cluster_base_rpr(cluster: &EditableCluster, fallback: &wordx_span::RunStyle) -> String {
    cluster
        .runs
        .first()
        .and_then(|r| r.rpr_xml.clone())
        .unwrap_or_else(|| RunBuilder::from_style("", fallback).build_rpr_xml())
}

fn build_cluster_edit_replacement(
    cluster: &EditableCluster,
    base_rpr: &str,
    local_edits: &[(usize, usize, String, String)],
    track_changes: bool,
    tb: &mut TrackChangeBuilder,
) -> Result<String, ReviewError> {
    let hay = &cluster.combined_text;
    if track_changes {
        let mut xml = String::new();
        let mut c = 0usize;
        for (s, e, before, after) in local_edits {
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
        Ok(xml)
    } else {
        let mut new_text = String::with_capacity(hay.len());
        let mut cursor = 0usize;
        for (s, e, _, after) in local_edits {
            new_text.push_str(&hay[cursor..*s]);
            new_text.push_str(after);
            cursor = *e;
        }
        new_text.push_str(&hay[cursor..]);
        Ok(format!(
            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(&new_text),
            escape_xml_text(&new_text)
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_caption_seq_cluster_xml(
    cluster: &EditableCluster,
    base_rpr: &str,
    abs_start: usize,
    abs_end: usize,
    prefix_before_num: &str,
    seq_id: &str,
    num_str: &str,
    suffix_after_num: &str,
    bm_id: u64,
    bm_name: &str,
) -> String {
    let hay = &cluster.combined_text;
    let lead_txt = &hay[..abs_start];
    let tail_txt = &hay[abs_end..];
    let seq_field = build_complex_field(base_rpr, &format!(" SEQ {seq_id} \\* ARABIC "), num_str);

    let mut xml = String::new();
    if !lead_txt.is_empty() {
        xml.push_str(&format!(
            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(lead_txt),
            escape_xml_text(lead_txt)
        ));
    }
    if cluster.ins_wrapper.is_some() {
        xml.push_str("</w:ins>");
    }
    xml.push_str(&format!(
        r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>"#,
        escape_xml_attr(bm_name)
    ));
    if !prefix_before_num.is_empty() {
        xml.push_str(&format!(
            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(prefix_before_num),
            escape_xml_text(prefix_before_num)
        ));
    }
    xml.push_str(&seq_field);
    if !suffix_after_num.is_empty() {
        xml.push_str(&format!(
            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(suffix_after_num),
            escape_xml_text(suffix_after_num)
        ));
    }
    xml.push_str(&format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>"#));
    if let Some(ref ins) = cluster.ins_wrapper {
        xml.push_str(&ins.open_tag);
    }
    if !tail_txt.is_empty() {
        xml.push_str(&format!(
            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(tail_txt),
            escape_xml_text(tail_txt)
        ));
    }
    xml
}

fn build_linked_prose_cluster_xml(
    cluster: &EditableCluster,
    base_rpr: &str,
    local_matches: &[(usize, usize, String, String)],
) -> String {
    let hay = &cluster.combined_text;
    let mut xml = String::new();
    let mut cursor = 0usize;
    for (s, e, matched, bm) in local_matches {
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
        let ref_field = build_complex_field(base_rpr, &format!(" REF {bm} \\h "), matched);
        xml.push_str(&ref_field);
        if let Some(ref ins) = cluster.ins_wrapper {
            xml.push_str(&ins.open_tag);
        }
        cursor = *e;
    }
    if cursor < hay.len() {
        let tail = &hay[cursor..];
        xml.push_str(&format!(
            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(tail),
            escape_xml_text(tail)
        ));
    }
    xml
}

fn apply_block_reorder(
    doc_xml: &str,
    kind_label: &str,
    items: &[(usize, ByteSpan)],
    new_order: Option<&[usize]>,
    delete_nums: &[usize],
) -> Result<(String, Vec<usize>), ReviewError> {
    let physical_before: Vec<usize> = items.iter().map(|(n, _)| *n).collect();
    let block_map: HashMap<usize, ByteSpan> = items.iter().copied().collect();
    let delete_set: HashSet<usize> = delete_nums.iter().copied().collect();

    for &d in &delete_set {
        if !block_map.contains_key(&d) {
            return Err(ReviewError::Edit(format!(
                "cannot delete {kind_label} {d}: not found among detected {kind_label}s ({physical_before:?})"
            )));
        }
    }

    let surviving_slots: Vec<(usize, ByteSpan)> = items
        .iter()
        .copied()
        .filter(|(n, _)| !delete_set.contains(n))
        .collect();
    let surviving_set: HashSet<usize> = surviving_slots.iter().map(|(n, _)| *n).collect();

    let desired_order: Vec<usize> = if let Some(ord) = new_order {
        let mut seen = HashSet::new();
        for &n in ord {
            if !surviving_set.contains(&n) {
                return Err(ReviewError::Edit(format!(
                    "{kind_label} {n} in --order is either missing or listed in --delete"
                )));
            }
            if !seen.insert(n) {
                return Err(ReviewError::Edit(format!(
                    "duplicate {kind_label} {n} in --order"
                )));
            }
        }
        if ord.len() != surviving_slots.len() {
            let missing: Vec<usize> = surviving_slots
                .iter()
                .map(|(n, _)| *n)
                .filter(|n| !seen.contains(n))
                .collect();
            return Err(ReviewError::Edit(format!(
                "--order must specify all surviving {kind_label}s exactly once (missing {missing:?})"
            )));
        }
        ord.to_vec()
    } else {
        surviving_slots.iter().map(|(n, _)| *n).collect()
    };

    let mut patches = PatchSet::new();
    for &d in &delete_set {
        patches.delete(block_map[&d]);
    }
    for ((slot_num, slot_span), &target_num) in surviving_slots.iter().zip(desired_order.iter()) {
        if *slot_num != target_num {
            let src_xml = block_map[&target_num].slice(doc_xml);
            patches.replace(*slot_span, src_xml);
        }
    }

    let reordered_xml = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((reordered_xml, physical_before))
}

fn format_compressed_numbers_with_prefix(nums: &[usize], prefix: &str) -> String {
    if nums.len() == 1 {
        return format!("{prefix}{}", nums[0]);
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
            parts.push(format!("{prefix}{start}–{prefix}{end}"));
        } else {
            parts.push(format!("{prefix}{start}"));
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

// ---------------------------------------------------------------------------
// Table cross-reference engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableScope {
    Main,
    ExtendedData,
    Supplementary,
}

impl TableScope {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "main" | "" => Ok(Self::Main),
            "extended" | "extended_data" | "extended-data" | "ed" => Ok(Self::ExtendedData),
            "supplementary" | "supp" | "s" => Ok(Self::Supplementary),
            other => Err(ReviewError::Edit(format!(
                "unknown table scope '{other}' (expected main|extended_data|supplementary)"
            ))),
        }
    }

    fn seq_identifier(self) -> &'static str {
        match self {
            TableScope::Main => "Table",
            TableScope::ExtendedData => "ExtendedDataTable",
            TableScope::Supplementary => "SupplementaryTable",
        }
    }

    fn bookmark_name(self, num: usize) -> String {
        match self {
            TableScope::Main => format!("_RefWordxTbl{num}"),
            TableScope::ExtendedData => format!("_RefWordxEDTbl{num}"),
            TableScope::Supplementary => format!("_RefWordxSuppTbl{num}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableBlock {
    pub number: usize,
    pub table_idx: Option<usize>,
    pub caption_para: usize,
    pub span: ByteSpan,
    pub bookmark_name: Option<String>,
    pub seq_field_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableSyncReport {
    pub scope: TableScope,
    pub tables_detected: usize,
    pub number_mapping: Vec<(usize, usize)>,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
    pub native_xrefs_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableReorderReport {
    pub scope: TableScope,
    pub deleted: Vec<usize>,
    pub physical_order_before: Vec<usize>,
    pub sync: TableSyncReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkTableXrefReport {
    pub scope: TableScope,
    pub captions_linked: usize,
    pub prose_refs_linked: usize,
    pub bookmarks_created: Vec<String>,
}

fn table_scope_of(extra_prefix: &str, s_prefix: &str) -> TableScope {
    let lower = extra_prefix.to_ascii_lowercase();
    if lower.contains("extended") {
        TableScope::ExtendedData
    } else if lower.contains("supp") || !s_prefix.is_empty() {
        TableScope::Supplementary
    } else {
        TableScope::Main
    }
}

fn find_adjacent_unclaimed_table(
    index: &DocumentIndex,
    para_span: ByteSpan,
    claimed_tables: &HashSet<usize>,
) -> Option<usize> {
    // Prefer a table immediately following the caption (standard above-table caption),
    // allowing empty spacer paragraphs between them, with no non-empty paragraph or other table in between.
    if let Some(tbl) = index
        .tables
        .iter()
        .find(|t| t.span.start >= para_span.end)
    {
        if !claimed_tables.contains(&tbl.index) {
            let has_non_empty_between = index.paragraphs.iter().any(|p| {
                !p.in_table
                    && p.span.start >= para_span.end
                    && p.span.end <= tbl.span.start
                    && !p.final_text.trim().is_empty()
            });
            if !has_non_empty_between {
                return Some(tbl.index);
            }
        }
    }

    // Fallback: table immediately preceding the caption.
    if let Some(tbl) = index
        .tables
        .iter()
        .rev()
        .find(|t| t.span.end <= para_span.start)
    {
        if !claimed_tables.contains(&tbl.index) {
            let has_non_empty_between = index.paragraphs.iter().any(|p| {
                !p.in_table
                    && p.span.start >= tbl.span.end
                    && p.span.end <= para_span.start
                    && !p.final_text.trim().is_empty()
            });
            if !has_non_empty_between {
                return Some(tbl.index);
            }
        }
    }

    None
}

/// Detects table caption paragraphs (and adjacent `<w:tbl>` blocks) matching `scope` in document order.
pub fn detect_table_blocks(
    _doc_xml: &str,
    index: &DocumentIndex,
    scope: TableScope,
) -> Result<Vec<TableBlock>, ReviewError> {
    let cap_re = Regex::new(
        r"(?i)^((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Tables?)\s+(S?)(\d+)(\s*(?:\||\.|:|—|–|-|$|\())?",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    struct Candidate {
        p_idx: usize,
        num: usize,
        has_cap_punct: bool,
        seq_field_idx: Option<usize>,
    }

    let mut candidates = Vec::new();
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        if para.in_table || para.in_textbox {
            continue;
        }
        let trimmed = para.final_text.trim();
        let Some(caps) = cap_re.captures(trimmed) else {
            continue;
        };
        let extra = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let s_prefix = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        if table_scope_of(extra, s_prefix) != scope {
            continue;
        }
        let Ok(num) = caps.get(4).unwrap().as_str().parse::<usize>() else {
            continue;
        };
        let has_cap_punct = caps
            .get(5)
            .is_some_and(|m| !m.as_str().trim().is_empty() || m.end() == trimmed.len());
        let seq_field = index.fields.iter().find(|f| {
            f.para_idx == Some(p_idx)
                && f.balanced
                && parse_seq_identifier(&f.instr_text)
                    .is_some_and(|id| id.eq_ignore_ascii_case(scope.seq_identifier()))
        });
        candidates.push(Candidate {
            p_idx,
            num,
            has_cap_punct,
            seq_field_idx: seq_field.map(|f| f.index),
        });
    }

    // Pass 1: let strong captions (with punctuation or SEQ field) claim their adjacent tables first
    // so prose sentences like "Table 1 summarizes..." never steal a table from a caption below it.
    let mut claimed_tables: HashSet<usize> = HashSet::new();
    let mut assigned: Vec<(usize, Option<usize>)> = Vec::with_capacity(candidates.len());
    let mut strong_table_map: HashMap<usize, Option<usize>> = HashMap::new();

    for c in candidates
        .iter()
        .filter(|c| c.has_cap_punct || c.seq_field_idx.is_some())
    {
        let tbl_idx =
            find_adjacent_unclaimed_table(index, index.paragraphs[c.p_idx].span, &claimed_tables);
        if let Some(ti) = tbl_idx {
            claimed_tables.insert(ti);
        }
        strong_table_map.insert(c.p_idx, tbl_idx);
    }

    for c in &candidates {
        if let Some(&tbl_idx) = strong_table_map.get(&c.p_idx) {
            assigned.push((c.p_idx, tbl_idx));
        } else {
            let tbl_idx = find_adjacent_unclaimed_table(
                index,
                index.paragraphs[c.p_idx].span,
                &claimed_tables,
            );
            if let Some(ti) = tbl_idx {
                claimed_tables.insert(ti);
                assigned.push((c.p_idx, Some(ti)));
            }
        }
    }

    let mut blocks = Vec::new();
    for (p_idx, table_idx) in assigned {
        let c = candidates.iter().find(|x| x.p_idx == p_idx).unwrap();
        let para = &index.paragraphs[p_idx];
        let span = match table_idx {
            Some(ti) => {
                let t_span = index.tables[ti].span;
                ByteSpan {
                    start: t_span.start.min(para.span.start),
                    end: t_span.end.max(para.span.end),
                }
            }
            None => para.span,
        };
        let bookmark_name = index
            .bookmarks
            .iter()
            .find(|b| b.para_idx == Some(p_idx) && !b.name.starts_with("_GoBack"))
            .map(|b| b.name.clone());

        blocks.push(TableBlock {
            number: c.num,
            table_idx,
            caption_para: p_idx,
            span,
            bookmark_name,
            seq_field_idx: c.seq_field_idx,
        });
    }

    Ok(blocks)
}

/// Automatically computes `old_num -> 1..=N` from current table order in the document and
/// performs a single-pass collision-free rewrite across all captions, single mentions (`Table 2`, `Table S1`),
/// compound ranges (`Tables 1–3`, `Tables S1–S3`), lists (`Tables 1, 3, and 5`), and native `SEQ`/`REF` fields.
pub fn sync_tables_auto(
    doc_xml: &str,
    scope: TableScope,
    opts: &EditOptions,
) -> Result<(String, TableSyncReport), ReviewError> {
    let (after_native, native_rep) = sync_native_xrefs(doc_xml)?;
    let working_xml = if native_rep.seq_updated + native_rep.ref_updated > 0 {
        after_native
    } else {
        doc_xml.to_string()
    };

    let index = DocumentIndex::parse(&working_xml)?;
    let blocks = detect_table_blocks(&working_xml, &index, scope)?;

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
            TableSyncReport {
                scope,
                tables_detected: 0,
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
        r"\b((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Tables?)(\s+)(S?\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?(?:\s*(?:[–-]|,|and|&)\s*(?:and\s+)?S?\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)*)\b",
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
                let tbl_word = caps.get(2).unwrap().as_str();
                let space = caps.get(3).unwrap().as_str();
                let num_expr = caps.get(4).unwrap().as_str();
                let s_marker = if num_expr.starts_with('S') || num_expr.starts_with('s') {
                    "S"
                } else {
                    ""
                };
                if table_scope_of(extra_prefix, s_marker) != scope {
                    continue;
                }

                if let Some(new_expr) = rewrite_table_number_expr(
                    num_expr,
                    &id_map,
                    p_idx,
                    full.as_str(),
                    &mut dangling_refs,
                ) {
                    let adjusted_word = adjust_table_word_plurality(tbl_word, &new_expr);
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

            let base_rpr = cluster_base_rpr(&cluster, &style.run_style);
            let replacement_xml = build_cluster_edit_replacement(
                &cluster,
                &base_rpr,
                &local_edits,
                opts.track_changes,
                &mut tb,
            )?;
            patches.replace(cluster_byte_span(&cluster), replacement_xml);
        }
    }

    let final_xml = if changes.is_empty() {
        working_xml
    } else {
        patches.apply(&working_xml)?
    };

    let report = TableSyncReport {
        scope,
        tables_detected: blocks.len(),
        number_mapping: mapping_pairs,
        replacements: changes.len(),
        paragraphs_modified: modified_paras.len(),
        changes,
        dangling_refs,
        native_xrefs_updated: native_rep.seq_updated + native_rep.ref_updated,
    };

    Ok((final_xml, report))
}

fn rewrite_table_number_expr(
    expr: &str,
    id_map: &HashMap<usize, usize>,
    para_index: usize,
    full_match: &str,
    dangling: &mut Vec<DanglingRef>,
) -> Option<String> {
    let trimmed = expr.trim();
    let s_prefix = if trimmed.starts_with('S') {
        "S"
    } else if trimmed.starts_with('s') {
        "s"
    } else {
        ""
    };

    let single_re = Regex::new(r"^[Ss]?(\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?$").ok()?;
    if let Some(caps) = single_re.captures(trimmed) {
        let old_n = caps.get(1)?.as_str().parse::<usize>().ok()?;
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        return match id_map.get(&old_n) {
            Some(&new_n) => Some(format!("{s_prefix}{new_n}{suffix}")),
            None => {
                dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_n),
                    reason: format!("table {old_n} no longer exists in document"),
                });
                None
            }
        };
    }

    let token_re = Regex::new(r"[Ss]?(\d+)\s*[–-]\s*[Ss]?(\d+)|[Ss]?(\d+)").ok()?;
    let mut expanded = Vec::new();
    for caps in token_re.captures_iter(trimmed) {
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
                reason: format!("table {old_n} inside '{full_match}' was deleted"),
            }),
        }
    }

    if mapped.is_empty() {
        return None;
    }

    mapped.sort_unstable();
    mapped.dedup();
    Some(format_compressed_numbers_with_prefix(&mapped, s_prefix))
}

fn adjust_table_word_plurality(word: &str, new_expr: &str) -> String {
    let stripped = new_expr
        .strip_prefix('S')
        .or_else(|| new_expr.strip_prefix('s'))
        .unwrap_or(new_expr);
    let is_single = !stripped.is_empty() && stripped.chars().all(|c| c.is_ascii_digit());
    if is_single {
        match word {
            "Tables" => "Table".to_string(),
            "tables" => "table".to_string(),
            _ => word.to_string(),
        }
    } else {
        word.to_string()
    }
}

/// Physically deletes and/or reorders table+caption blocks in `doc_xml`,
/// then runs [`sync_tables_auto`] so captions and all prose references renumber cleanly to `1..=K`.
pub fn reorder_tables(
    doc_xml: &str,
    scope: TableScope,
    new_order: Option<&[usize]>,
    delete_nums: &[usize],
    opts: &EditOptions,
) -> Result<(String, TableReorderReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_table_blocks(doc_xml, &index, scope)?;
    if blocks.is_empty() {
        return Err(ReviewError::Edit(format!(
            "no {:?} table blocks detected in document",
            scope
        )));
    }

    let items: Vec<(usize, ByteSpan)> = blocks.iter().map(|b| (b.number, b.span)).collect();
    let (reordered_xml, physical_before) =
        apply_block_reorder(doc_xml, "table", &items, new_order, delete_nums)?;

    let (synced_xml, sync_rep) = sync_tables_auto(&reordered_xml, scope, opts)?;

    Ok((
        synced_xml,
        TableReorderReport {
            scope,
            deleted: delete_nums.to_vec(),
            physical_order_before: physical_before,
            sync: sync_rep,
        },
    ))
}

/// Upgrades plain-text table captions (`Table N`, `Extended Data Table N`, `Supplementary Table N`, `Table SN`)
/// into Word native bookmarks + `SEQ` fields, and upgrades single prose references into clickable
/// `REF _RefWordxTblN \h` fields (preserving subpanel letters like `Table 1a` outside the field).
pub fn link_table_xrefs(
    doc_xml: &str,
    scope: TableScope,
) -> Result<(String, LinkTableXrefReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_table_blocks(doc_xml, &index, scope)?;
    if blocks.is_empty() {
        return Ok((
            doc_xml.to_string(),
            LinkTableXrefReport {
                scope,
                captions_linked: 0,
                prose_refs_linked: 0,
                bookmarks_created: Vec::new(),
            },
        ));
    }

    let mut next_bm_id = next_bookmark_id(&index);
    let seq_id = scope.seq_identifier();
    let mut tbl_to_bm: HashMap<usize, String> = HashMap::new();
    let mut caption_para_set: HashSet<usize> = HashSet::new();
    for b in &blocks {
        caption_para_set.insert(b.caption_para);
        let bm = b
            .bookmark_name
            .clone()
            .unwrap_or_else(|| scope.bookmark_name(b.number));
        tbl_to_bm.insert(b.number, bm);
    }

    let cap_prefix_re = Regex::new(
        r"^((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Tables?)(\s+)(S?)(\d+)\b",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let prose_single_re = Regex::new(
        r"\b((?:Extended\s+Data\s+|Supplementary\s+|Supp\.\s+)?)(Tables?)(\s+)(S?)(\d+)",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;

    let compound_after_re = Regex::new(
        r"^(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*(?:[–-]|,|and\b|&)\s*(?:and\s+)?[Ss]?\d",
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
                    let prefix_end = caps
                        .get(4)
                        .map(|m| m.end())
                        .unwrap_or_else(|| caps.get(3).unwrap().end());
                    let prefix_with_s = &hay[trimmed_lead..trimmed_lead + prefix_end];
                    let num_str = caps.get(5).unwrap().as_str();

                    let bm_name = tbl_to_bm[&blk.number].clone();
                    let bm_id = next_bm_id;
                    next_bm_id += 1;
                    bookmarks_created.push(bm_name.clone());
                    captions_linked += 1;

                    let base_rpr = cluster_base_rpr(first_cluster, &style.run_style);
                    let xml = build_caption_seq_cluster_xml(
                        first_cluster,
                        &base_rpr,
                        abs_start,
                        abs_end,
                        prefix_with_s,
                        seq_id,
                        num_str,
                        "",
                        bm_id,
                        &bm_name,
                    );
                    patches.replace(cluster_byte_span(first_cluster), xml);
                }
            }
            continue;
        }

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_matches: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in prose_single_re.captures_iter(hay) {
                let full = caps.get(0).unwrap();
                let extra = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let s_prefix = caps.get(4).map(|m| m.as_str()).unwrap_or("");
                if table_scope_of(extra, s_prefix) != scope {
                    continue;
                }
                let after_slice = &hay[full.end()..];
                if compound_after_re.is_match(after_slice) {
                    continue;
                }
                let Ok(n) = caps.get(5).unwrap().as_str().parse::<usize>() else {
                    continue;
                };
                let Some(bm) = tbl_to_bm.get(&n) else {
                    continue;
                };
                local_matches.push((
                    full.start(),
                    full.end(),
                    full.as_str().to_string(),
                    bm.clone(),
                ));
            }
            if local_matches.is_empty() {
                continue;
            }

            let base_rpr = cluster_base_rpr(&cluster, &style.run_style);
            let xml = build_linked_prose_cluster_xml(&cluster, &base_rpr, &local_matches);
            prose_refs_linked += local_matches.len();
            patches.replace(cluster_byte_span(&cluster), xml);
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        LinkTableXrefReport {
            scope,
            captions_linked,
            prose_refs_linked,
            bookmarks_created,
        },
    ))
}

// ---------------------------------------------------------------------------
// Equation cross-reference engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquationKind {
    EqArr,
    Caption,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquationBlock {
    pub number: usize,
    pub kind: EquationKind,
    pub para_idx: usize,
    pub span: ByteSpan,
    pub num_text_span: Option<ByteSpan>,
    pub bookmark_name: Option<String>,
    pub seq_field_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquationSyncReport {
    pub equations_detected: usize,
    pub number_mapping: Vec<(usize, usize)>,
    pub eq_arr_updated: usize,
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberEdit>,
    pub dangling_refs: Vec<DanglingRef>,
    pub native_xrefs_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkEquationXrefReport {
    pub equations_linked: usize,
    pub prose_refs_linked: usize,
    pub bookmarks_created: Vec<String>,
}

#[derive(Debug, Clone)]
struct MathTextTok {
    raw_span: ByteSpan,
    text: String,
    in_paren_delim: bool,
}

fn find_eq_arr_number(doc_xml: &str, para_span: ByteSpan) -> Option<(usize, ByteSpan)> {
    let base = para_span.start;
    let para_xml = para_span.slice(doc_xml);
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut eq_arr_depth = 0usize;
    let mut top_e_depth = 0usize;
    let mut skip_depth = 0usize;
    let mut in_mt = false;
    let mut d_stack: Vec<(bool, char, char)> = Vec::new();
    let mut tokens: Vec<MathTextTok> = Vec::new();

    let extract_from_tokens = |toks: &[MathTextTok]| -> Option<(usize, ByteSpan)> {
        if toks.is_empty() {
            return None;
        }
        // Pattern 1: `<m:t>#</m:t>` followed by `<m:d><m:e><m:r><m:t>N</m:t></m:r></m:e></m:d>`
        for win_idx in 0..toks.len().saturating_sub(1) {
            let prev = &toks[win_idx];
            let curr = &toks[win_idx + 1];
            if prev.text.trim_end().ends_with('#') && curr.in_paren_delim {
                let trimmed = curr.text.trim();
                if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(n) = trimmed.parse::<usize>() {
                        let raw = curr.raw_span.slice(doc_xml);
                        if let Some(pos) = raw.find(trimmed) {
                            return Some((
                                n,
                                ByteSpan {
                                    start: curr.raw_span.start + pos,
                                    end: curr.raw_span.start + pos + trimmed.len(),
                                },
                            ));
                        }
                    }
                }
            }
        }
        // Pattern 2: `#(N)` in one or across adjacent `<m:t>` tokens
        if let Some(hash_idx) = toks.iter().rposition(|t| t.text.contains('#')) {
            let mut joined = String::new();
            let mut ranges: Vec<(usize, usize, usize)> = Vec::new();
            for (idx, t) in toks.iter().enumerate().skip(hash_idx) {
                let start = joined.len();
                joined.push_str(&t.text);
                ranges.push((idx, start, joined.len()));
            }
            if let Some(hash_pos) = joined.rfind('#') {
                let re = Regex::new(r"^#\s*\((\d+)\)\s*$").ok()?;
                if let Some(caps) = re.captures(&joined[hash_pos..]) {
                    let m = caps.get(1)?;
                    let abs_num_start = hash_pos + m.start();
                    let abs_num_end = hash_pos + m.end();
                    let n = m.as_str().parse::<usize>().ok()?;
                    for (tok_idx, s, e) in ranges {
                        if abs_num_start >= s && abs_num_end <= e {
                            let tok = &toks[tok_idx];
                            let raw = tok.raw_span.slice(doc_xml);
                            let offset_in_tok = abs_num_start - s;
                            if raw.get(offset_in_tok..offset_in_tok + m.as_str().len())
                                == Some(m.as_str())
                            {
                                return Some((
                                    n,
                                    ByteSpan {
                                        start: tok.raw_span.start + offset_in_tok,
                                        end: tok.raw_span.start + offset_in_tok + m.as_str().len(),
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
        None
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            return None;
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                match qn.as_ref() {
                    b"m:eqArr" => {
                        eq_arr_depth += 1;
                        tokens.clear();
                    }
                    b"m:eqArrPr" | b"m:ctrlPr" | b"m:rPr" | b"w:rPr" if eq_arr_depth > 0 => {
                        skip_depth += 1;
                    }
                    b"m:e" if eq_arr_depth > 0 && skip_depth == 0 => {
                        top_e_depth += 1;
                    }
                    b"m:d" if eq_arr_depth > 0 && skip_depth == 0 => {
                        d_stack.push((false, '(', ')'));
                    }
                    b"m:dPr" if eq_arr_depth > 0 && skip_depth == 0 => {
                        if let Some(d) = d_stack.last_mut() {
                            d.0 = true;
                        }
                    }
                    b"m:t" if eq_arr_depth > 0 && skip_depth == 0 => {
                        in_mt = true;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if eq_arr_depth > 0 && skip_depth == 0 {
                    if qn.as_ref() == b"m:begChr" && d_stack.last().is_some_and(|d| d.0) {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == b"m:val" {
                                if let Some(ch) = String::from_utf8_lossy(&a.value).chars().next() {
                                    if let Some(d) = d_stack.last_mut() {
                                        d.1 = ch;
                                    }
                                }
                            }
                        }
                    } else if qn.as_ref() == b"m:endChr" && d_stack.last().is_some_and(|d| d.0) {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == b"m:val" {
                                if let Some(ch) = String::from_utf8_lossy(&a.value).chars().next() {
                                    if let Some(d) = d_stack.last_mut() {
                                        d.2 = ch;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Event::Text(ref e) if in_mt && eq_arr_depth > 0 && skip_depth == 0 => {
                let text = e.unescape().ok()?.into_owned();
                let in_paren_delim = d_stack.last().is_some_and(|&(_, b, end_c)| b == '(' && end_c == ')');
                tokens.push(MathTextTok {
                    raw_span: ByteSpan {
                        start: base + ev_start,
                        end: base + ev_end,
                    },
                    text,
                    in_paren_delim,
                });
            }
            Event::End(ref e) => {
                let qn = e.name();
                match qn.as_ref() {
                    b"m:t" => in_mt = false,
                    b"m:eqArrPr" | b"m:ctrlPr" | b"m:rPr" | b"w:rPr" if eq_arr_depth > 0 => {
                        skip_depth = skip_depth.saturating_sub(1);
                    }
                    b"m:dPr" if eq_arr_depth > 0 && skip_depth == 0 => {
                        if let Some(d) = d_stack.last_mut() {
                            d.0 = false;
                        }
                    }
                    b"m:d" if eq_arr_depth > 0 && skip_depth == 0 => {
                        d_stack.pop();
                    }
                    b"m:e" if eq_arr_depth > 0 && skip_depth == 0 => {
                        top_e_depth = top_e_depth.saturating_sub(1);
                        if top_e_depth == 0 {
                            if let Some(found) = extract_from_tokens(&tokens) {
                                return Some(found);
                            }
                            tokens.clear();
                        }
                    }
                    b"m:eqArr" => {
                        if let Some(found) = extract_from_tokens(&tokens) {
                            return Some(found);
                        }
                        tokens.clear();
                        eq_arr_depth = eq_arr_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

/// Detects numbered display `<m:eqArr>` `#(n)` equations and caption equations in document order.
pub fn detect_equation_blocks(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Result<Vec<EquationBlock>, ReviewError> {
    let cap_re = Regex::new(
        r"(?i)^(Equations?|Eqns?\.?|Eqs?\.?)\s+(?:\((\d+)\)|(\d+))(\s*(?:\||\.|:|—|–|-|$|\())?",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;
    let trailing_paren_re = Regex::new(r"^\((\d+)\)$").map_err(|e| ReviewError::Edit(e.to_string()))?;

    let mut blocks = Vec::new();
    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let bookmark_name = index
            .bookmarks
            .iter()
            .find(|b| b.para_idx == Some(p_idx) && !b.name.starts_with("_GoBack"))
            .map(|b| b.name.clone());

        if para.has_math {
            if let Some((num, num_span)) = find_eq_arr_number(doc_xml, para.span) {
                blocks.push(EquationBlock {
                    number: num,
                    kind: EquationKind::EqArr,
                    para_idx: p_idx,
                    span: para.span,
                    num_text_span: Some(num_span),
                    bookmark_name,
                    seq_field_idx: None,
                });
                continue;
            }
        }

        let trimmed = para.final_text.trim();
        let seq_field = index.fields.iter().find(|f| {
            f.para_idx == Some(p_idx)
                && f.balanced
                && parse_seq_identifier(&f.instr_text).is_some_and(|id| {
                    id.eq_ignore_ascii_case("Equation")
                        || id.eq_ignore_ascii_case("Eq")
                        || id.eq_ignore_ascii_case("Eqn")
                })
        });

        if let Some(caps) = cap_re.captures(trimmed) {
            let num_str = caps
                .get(2)
                .or_else(|| caps.get(3))
                .map(|m| m.as_str())
                .unwrap_or("");
            let Ok(num) = num_str.parse::<usize>() else {
                continue;
            };
            let has_cap_punct = caps
                .get(4)
                .is_some_and(|m| !m.as_str().trim().is_empty() || m.end() == trimmed.len());
            if !has_cap_punct && seq_field.is_none() && !para.has_math {
                continue;
            }
            blocks.push(EquationBlock {
                number: num,
                kind: EquationKind::Caption,
                para_idx: p_idx,
                span: para.span,
                num_text_span: None,
                bookmark_name,
                seq_field_idx: seq_field.map(|f| f.index),
            });
            continue;
        }

        if let Some(caps) = trailing_paren_re.captures(trimmed) {
            let row_has_math = para.in_table
                && index.paragraphs.iter().any(|other| {
                    other.table_idx == para.table_idx && other.row_idx == para.row_idx && other.has_math
                });
            let adj_has_math = (p_idx > 0
                && index.paragraphs[p_idx - 1].has_math
                && index.paragraphs[p_idx - 1].final_text.trim().is_empty())
                || (p_idx + 1 < index.paragraphs.len()
                    && index.paragraphs[p_idx + 1].has_math
                    && index.paragraphs[p_idx + 1].final_text.trim().is_empty());

            if para.has_math || seq_field.is_some() || row_has_math || adj_has_math {
                if let Ok(num) = caps.get(1).unwrap().as_str().parse::<usize>() {
                    blocks.push(EquationBlock {
                        number: num,
                        kind: EquationKind::Caption,
                        para_idx: p_idx,
                        span: para.span,
                        num_text_span: None,
                        bookmark_name,
                        seq_field_idx: seq_field.map(|f| f.index),
                    });
                }
            }
        }
    }

    Ok(blocks)
}

/// Automatically computes `old_num -> 1..=N` from current equation order in the document and
/// renumbers display `<m:eqArr>` `#(n)` equations (mutating `<m:t>` directly via `PatchSet`,
/// never wrapping `<m:oMath>` inside `<w:ins>`/`<w:del>`), caption equations, prose mentions
/// (`Eq. (N)`, `Eqs. (2)–(4)`, `Equation N`), and native `SEQ`/`REF` fields with dangling ref detection.
pub fn sync_equations_auto(
    doc_xml: &str,
    opts: &EditOptions,
) -> Result<(String, EquationSyncReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_equation_blocks(doc_xml, &index)?;

    let mut id_map: HashMap<usize, usize> = HashMap::new();
    let mut mapping_pairs = Vec::with_capacity(blocks.len());
    for (i, blk) in blocks.iter().enumerate() {
        let new_num = i + 1;
        id_map.insert(blk.number, new_num);
        mapping_pairs.push((blk.number, new_num));
    }

    if blocks.is_empty() {
        let (after_native, native_rep) = sync_native_xrefs(doc_xml)?;
        let final_xml = if native_rep.seq_updated + native_rep.ref_updated > 0 {
            after_native
        } else {
            doc_xml.to_string()
        };
        return Ok((
            final_xml,
            EquationSyncReport {
                equations_detected: 0,
                number_mapping: mapping_pairs,
                eq_arr_updated: 0,
                replacements: 0,
                paragraphs_modified: 0,
                changes: Vec::new(),
                dangling_refs: native_rep.broken_refs,
                native_xrefs_updated: native_rep.seq_updated + native_rep.ref_updated,
            },
        ));
    }

    let ref_re = Regex::new(
        r"\b(Equations?|Eqns?\.?|Eqs?\.?)(\s+)((?:\(\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\)|\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)(?:\s*(?:[–-]|,|and|&)\s*(?:and\s+)?(?:\(\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\)|\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?))*|\(\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?(?:\s*(?:[–-]|,|and|&)\s*(?:and\s+)?\d+(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?)*\))",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;
    let trailing_cap_re = Regex::new(r"^\((\d+)\)$").map_err(|e| ReviewError::Edit(e.to_string()))?;

    let caption_para_map: HashMap<usize, &EquationBlock> =
        blocks.iter().map(|b| (b.para_idx, b)).collect();

    let mut tb = TrackChangeBuilder::new(
        &opts.author,
        opts.resolved_date(),
        index.revision_stats.max_id,
    );
    let mut patches = PatchSet::new();
    let mut eq_arr_updated = 0usize;
    let mut native_xrefs_updated = 0usize;
    let mut changes = Vec::new();
    let mut dangling_refs = Vec::new();
    let mut modified_paras = BTreeSet::new();

    let mut eq_bm_to_new: HashMap<String, usize> = HashMap::new();
    let mut eq_seq_to_new: HashMap<usize, usize> = HashMap::new();
    for (i, blk) in blocks.iter().enumerate() {
        let new_n = i + 1;
        if let Some(ref bm) = blk.bookmark_name {
            eq_bm_to_new.insert(bm.clone(), new_n);
        }
        if let Some(fi) = blk.seq_field_idx {
            eq_seq_to_new.insert(fi, new_n);
        }
    }

    // Update <m:eqArr> #(n) numbers directly on their <m:t> span (never wrap <m:oMath> in <w:ins>/<w:del>)
    for blk in &blocks {
        if blk.kind == EquationKind::EqArr {
            if let (Some(num_span), Some(&new_n)) = (blk.num_text_span, id_map.get(&blk.number)) {
                if blk.number != new_n {
                    patches.replace(num_span, new_n.to_string());
                    eq_arr_updated += 1;
                    modified_paras.insert(blk.para_idx);
                    changes.push(RenumberEdit {
                        para_index: blk.para_idx,
                        before: format!("#({})", blk.number),
                        after: format!("#({new_n})"),
                    });
                }
            }
        }
    }

    // Update SEQ Equation fields and REF fields pointing to equation bookmarks (plus broken bookmark detection)
    let bm_names: HashSet<&str> = index.bookmarks.iter().map(|b| b.name.as_str()).collect();
    for f in &index.fields {
        if !f.balanced {
            continue;
        }
        if let Some(&new_n) = eq_seq_to_new.get(&f.index) {
            let new_disp = new_n.to_string();
            if f.display_text.trim() != new_disp {
                if let Some((span, xml)) = build_field_display_replacement(doc_xml, f, &new_disp) {
                    patches.replace(span, xml);
                    native_xrefs_updated += 1;
                    if let Some(pi) = f.para_idx {
                        modified_paras.insert(pi);
                    }
                }
            }
        } else if let Some((kind, target)) = parse_ref_target(&f.instr_text) {
            if kind == "REF" {
                if let Some(&new_n) = eq_bm_to_new.get(&target) {
                    let new_disp = replace_last_number(&f.display_text, new_n);
                    if new_disp != f.display_text {
                        if let Some((span, xml)) =
                            build_field_display_replacement(doc_xml, f, &new_disp)
                        {
                            patches.replace(span, xml);
                            native_xrefs_updated += 1;
                            if let Some(pi) = f.para_idx {
                                modified_paras.insert(pi);
                            }
                        }
                    }
                } else if !bm_names.contains(target.as_str()) {
                    dangling_refs.push(DanglingRef {
                        para_index: f.para_idx.unwrap_or(0),
                        text: f.display_text.trim().to_string(),
                        missing_number: None,
                        reason: format!("bookmark '{target}' no longer exists"),
                    });
                }
            }
        }
    }

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters(doc_xml, para.span)?;
        let is_plain_trailing_cap = caption_para_map.get(&p_idx).is_some_and(|b| {
            b.kind == EquationKind::Caption
                && b.seq_field_idx.is_none()
                && trailing_cap_re.is_match(para.final_text.trim())
        });

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();

            if is_plain_trailing_cap {
                let trimmed = hay.trim();
                if let Some(caps) = trailing_cap_re.captures(trimmed) {
                    if let Ok(old_n) = caps.get(1).unwrap().as_str().parse::<usize>() {
                        if let Some(&new_n) = id_map.get(&old_n) {
                            if new_n != old_n {
                                let lead = hay.len() - hay.trim_start().len();
                                let end = lead + trimmed.len();
                                local_edits.push((
                                    lead,
                                    end,
                                    trimmed.to_string(),
                                    format!("({new_n})"),
                                ));
                            }
                        }
                    }
                }
            }

            if local_edits.is_empty() {
                for caps in ref_re.captures_iter(hay) {
                    let full = caps.get(0).unwrap();
                    let eq_word = caps.get(1).unwrap().as_str();
                    let space = caps.get(2).unwrap().as_str();
                    let num_expr = caps.get(3).unwrap().as_str();

                    if let Some(new_expr) = rewrite_equation_expr(
                        num_expr,
                        &id_map,
                        p_idx,
                        full.as_str(),
                        &mut dangling_refs,
                    ) {
                        let adjusted_word = adjust_eq_word_plurality(eq_word, &new_expr);
                        let replacement = format!("{adjusted_word}{space}{new_expr}");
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

            let base_rpr = cluster_base_rpr(&cluster, &style.run_style);
            let replacement_xml = build_cluster_edit_replacement(
                &cluster,
                &base_rpr,
                &local_edits,
                opts.track_changes,
                &mut tb,
            )?;
            patches.replace(cluster_byte_span(&cluster), replacement_xml);
        }
    }

    let final_xml = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        final_xml,
        EquationSyncReport {
            equations_detected: blocks.len(),
            number_mapping: mapping_pairs,
            eq_arr_updated,
            replacements: changes.len(),
            paragraphs_modified: modified_paras.len(),
            changes,
            dangling_refs,
            native_xrefs_updated,
        },
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EqParenStyle {
    EachParen,
    OuterParen,
    Plain,
}

fn rewrite_equation_expr(
    expr: &str,
    id_map: &HashMap<usize, usize>,
    para_index: usize,
    full_match: &str,
    dangling: &mut Vec<DanglingRef>,
) -> Option<String> {
    let trimmed = expr.trim();

    let single_paren_re = Regex::new(r"^\((\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\)$").ok()?;
    if let Some(caps) = single_paren_re.captures(trimmed) {
        let old_n = caps.get(1)?.as_str().parse::<usize>().ok()?;
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        return match id_map.get(&old_n) {
            Some(&new_n) => Some(format!("({new_n}{suffix})")),
            None => {
                dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_n),
                    reason: format!("equation {old_n} no longer exists in document"),
                });
                None
            }
        };
    }

    let single_plain_re = Regex::new(r"^(\d+)([a-zA-Z]+(?:[–-][a-zA-Z]+)?)?$").ok()?;
    if let Some(caps) = single_plain_re.captures(trimmed) {
        let old_n = caps.get(1)?.as_str().parse::<usize>().ok()?;
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        return match id_map.get(&old_n) {
            Some(&new_n) => Some(format!("{new_n}{suffix}")),
            None => {
                dangling.push(DanglingRef {
                    para_index,
                    text: full_match.to_string(),
                    missing_number: Some(old_n),
                    reason: format!("equation {old_n} no longer exists in document"),
                });
                None
            }
        };
    }

    let paren_style = if trimmed.starts_with('(') && trimmed.ends_with(')') {
        let inner = &trimmed[1..trimmed.len() - 1];
        if !inner.contains('(') && !inner.contains(')') {
            EqParenStyle::OuterParen
        } else {
            EqParenStyle::EachParen
        }
    } else if trimmed.contains('(') {
        EqParenStyle::EachParen
    } else {
        EqParenStyle::Plain
    };

    let token_re = Regex::new(r"\(?(\d+)\)?\s*[–-]\s*\(?(\d+)\)?|\(?(\d+)\)?").ok()?;
    let mut expanded = Vec::new();
    for caps in token_re.captures_iter(trimmed) {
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
                reason: format!("equation {old_n} inside '{full_match}' was deleted"),
            }),
        }
    }

    if mapped.is_empty() {
        return None;
    }

    mapped.sort_unstable();
    mapped.dedup();

    match paren_style {
        EqParenStyle::Plain => Some(format_compressed_numbers_with_prefix(&mapped, "")),
        EqParenStyle::OuterParen => {
            Some(format!("({})", format_compressed_numbers_with_prefix(&mapped, "")))
        }
        EqParenStyle::EachParen => {
            if mapped.len() == 1 {
                return Some(format!("({})", mapped[0]));
            }
            let mut parts: Vec<String> = Vec::new();
            let mut i = 0usize;
            while i < mapped.len() {
                let start = mapped[i];
                let mut end = start;
                while i + 1 < mapped.len() && mapped[i + 1] == end + 1 {
                    i += 1;
                    end = mapped[i];
                }
                if end > start {
                    parts.push(format!("({start})–({end})"));
                } else {
                    parts.push(format!("({start})"));
                }
                i += 1;
            }
            Some(match parts.len() {
                1 => parts[0].clone(),
                2 => format!("{} and {}", parts[0], parts[1]),
                _ => {
                    let last = parts.pop().unwrap();
                    format!("{}, and {last}", parts.join(", "))
                }
            })
        }
    }
}

fn adjust_eq_word_plurality(word: &str, new_expr: &str) -> String {
    let inner = new_expr
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(new_expr);
    let is_single = !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit());
    if is_single {
        match word {
            "Eqs." => "Eq.".to_string(),
            "Eqs" => "Eq".to_string(),
            "eqs." => "eq.".to_string(),
            "eqs" => "eq".to_string(),
            "Eqns." => "Eqn.".to_string(),
            "Eqns" => "Eqn".to_string(),
            "eqns." => "eqn.".to_string(),
            "eqns" => "eqn".to_string(),
            "Equations" => "Equation".to_string(),
            "equations" => "equation".to_string(),
            _ => word.to_string(),
        }
    } else {
        word.to_string()
    }
}

/// Bookmarks display `<m:eqArr>` `#(n)` equations and caption equations (`SEQ Equation`),
/// and upgrades single prose mentions (`Eq. (N)`, `Equation N`, `Equation Na` -> `[REF ...]a`)
/// into native `REF _RefWordxEqN \h` fields while leaving compound ranges intact.
pub fn link_equation_xrefs(doc_xml: &str) -> Result<(String, LinkEquationXrefReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let blocks = detect_equation_blocks(doc_xml, &index)?;
    if blocks.is_empty() {
        return Ok((
            doc_xml.to_string(),
            LinkEquationXrefReport {
                equations_linked: 0,
                prose_refs_linked: 0,
                bookmarks_created: Vec::new(),
            },
        ));
    }

    let mut next_bm_id = next_bookmark_id(&index);
    let mut eq_to_bm: HashMap<usize, String> = HashMap::new();
    let mut eq_para_set: HashSet<usize> = HashSet::new();
    for b in &blocks {
        eq_para_set.insert(b.para_idx);
        let bm = b
            .bookmark_name
            .clone()
            .unwrap_or_else(|| format!("_RefWordxEq{}", b.number));
        eq_to_bm.insert(b.number, bm);
    }

    let cap_prefix_re =
        Regex::new(r"^(Equations?|Eqns?\.?|Eqs?\.?)(\s+)(\(?)(\d+)(\)?)\b")
            .map_err(|e| ReviewError::Edit(e.to_string()))?;
    let trailing_paren_re = Regex::new(r"^\((\d+)\)$").map_err(|e| ReviewError::Edit(e.to_string()))?;
    let prose_single_re = Regex::new(
        r"\b(Equations?|Eqns?\.?|Eqs?\.?)(\s+)(\(\d+(?:[a-zA-Z]+)?\)|\d+)",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;
    let compound_after_re = Regex::new(
        r"^(?:[a-zA-Z]+(?:[–-][a-zA-Z]+)?)?\s*(?:[–-]|,|and\b|&)\s*(?:and\s+)?\(?\d",
    )
    .map_err(|e| ReviewError::Edit(e.to_string()))?;
    let digits_re = Regex::new(r"\d+").map_err(|e| ReviewError::Edit(e.to_string()))?;

    let mut patches = PatchSet::new();
    let mut equations_linked = 0usize;
    let mut prose_refs_linked = 0usize;
    let mut bookmarks_created = Vec::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters(doc_xml, para.span)?;

        if eq_para_set.contains(&p_idx) {
            let blk = blocks.iter().find(|b| b.para_idx == p_idx).unwrap();
            match blk.kind {
                EquationKind::EqArr => {
                    if blk.bookmark_name.is_none() {
                        if let Some(m_span) = index
                            .math_spans
                            .iter()
                            .filter(|m| m.para_idx == Some(p_idx))
                            .max_by_key(|m| m.is_display)
                        {
                            let bm_name = eq_to_bm[&blk.number].clone();
                            let bm_id = next_bm_id;
                            next_bm_id += 1;
                            patches.insert_at(
                                m_span.span.start,
                                format!(
                                    r#"<w:bookmarkStart w:id="{bm_id}" w:name="{}"/>"#,
                                    escape_xml_attr(&bm_name)
                                ),
                            );
                            patches.insert_at(
                                m_span.span.end,
                                format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>"#),
                            );
                            bookmarks_created.push(bm_name);
                            equations_linked += 1;
                        }
                    }
                }
                EquationKind::Caption => {
                    if blk.seq_field_idx.is_some() {
                        continue;
                    }
                    let bm_name = eq_to_bm[&blk.number].clone();
                    if let Some(first_cluster) = clusters.first() {
                        let hay = &first_cluster.combined_text;
                        let trimmed_lead = hay.len() - hay.trim_start().len();
                        if !first_cluster.runs.is_empty() {
                            if let Some(caps) = cap_prefix_re.captures(&hay[trimmed_lead..]) {
                                let m_full = caps.get(0).unwrap();
                                let abs_start = trimmed_lead + m_full.start();
                                let abs_end = trimmed_lead + m_full.end();
                                let prefix_end = caps.get(3).unwrap().end();
                                let prefix_str = &hay[trimmed_lead..trimmed_lead + prefix_end];
                                let num_str = caps.get(4).unwrap().as_str();
                                let suffix_str = caps.get(5).map(|m| m.as_str()).unwrap_or("");

                                let bm_id = next_bm_id;
                                next_bm_id += 1;
                                bookmarks_created.push(bm_name.clone());
                                equations_linked += 1;

                                let base_rpr = cluster_base_rpr(first_cluster, &style.run_style);
                                let xml = build_caption_seq_cluster_xml(
                                    first_cluster,
                                    &base_rpr,
                                    abs_start,
                                    abs_end,
                                    prefix_str,
                                    "Equation",
                                    num_str,
                                    suffix_str,
                                    bm_id,
                                    &bm_name,
                                );
                                patches.replace(cluster_byte_span(first_cluster), xml);
                                continue;
                            }
                        }
                    }
                    if let Some(last_cluster) = clusters.last() {
                        if !last_cluster.runs.is_empty() {
                            let hay = &last_cluster.combined_text;
                            let trimmed_lead = hay.len() - hay.trim_start().len();
                            let trimmed = hay.trim();
                            if let Some(caps) = trailing_paren_re.captures(trimmed) {
                                let abs_start = trimmed_lead;
                                let abs_end = trimmed_lead + trimmed.len();
                                let num_str = caps.get(1).unwrap().as_str();

                                let bm_id = next_bm_id;
                                next_bm_id += 1;
                                bookmarks_created.push(bm_name.clone());
                                equations_linked += 1;

                                let base_rpr = cluster_base_rpr(last_cluster, &style.run_style);
                                let xml = build_caption_seq_cluster_xml(
                                    last_cluster,
                                    &base_rpr,
                                    abs_start,
                                    abs_end,
                                    "(",
                                    "Equation",
                                    num_str,
                                    ")",
                                    bm_id,
                                    &bm_name,
                                );
                                patches.replace(cluster_byte_span(last_cluster), xml);
                            }
                        }
                    }
                }
            }
            continue;
        }

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_matches: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in prose_single_re.captures_iter(hay) {
                let full = caps.get(0).unwrap();
                let after_slice = &hay[full.end()..];
                if compound_after_re.is_match(after_slice) {
                    continue;
                }
                let expr = caps.get(3).unwrap().as_str();
                let Some(num_m) = digits_re.find(expr) else {
                    continue;
                };
                let Ok(n) = num_m.as_str().parse::<usize>() else {
                    continue;
                };
                let Some(bm) = eq_to_bm.get(&n) else {
                    continue;
                };
                local_matches.push((
                    full.start(),
                    full.end(),
                    full.as_str().to_string(),
                    bm.clone(),
                ));
            }
            if local_matches.is_empty() {
                continue;
            }

            let base_rpr = cluster_base_rpr(&cluster, &style.run_style);
            let xml = build_linked_prose_cluster_xml(&cluster, &base_rpr, &local_matches);
            prose_refs_linked += local_matches.len();
            patches.replace(cluster_byte_span(&cluster), xml);
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated,
        LinkEquationXrefReport {
            equations_linked,
            prose_refs_linked,
            bookmarks_created,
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

    #[test]
    fn link_figure_xrefs_splits_subpanels_and_skips_compound_ranges() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>See Fig. 1a and Fig. 2a–c, plus Figs. 2–5, Figs. 2, 4, and 7, and Figs. 1a and 2b.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 1 | First.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 2 | Second.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p><w:p><w:r><w:t>Fig. 7 | Seventh.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let (linked, rep) = link_figure_xrefs(doc, FigureScope::Main).unwrap();
        verify_well_formed_xml(&linked).unwrap();
        assert_eq!(rep.captions_linked, 3);
        // Only Fig. 1a and Fig. 2a–c are single refs; Figs. 2–5, Figs. 2, 4, and 7, Figs. 1a and 2b are skipped.
        assert_eq!(rep.prose_refs_linked, 2);

        let idx = DocumentIndex::parse(&linked).unwrap();
        let ref_fields: Vec<&FieldSpan> = idx
            .fields
            .iter()
            .filter(|f| f.instr_text.contains("REF "))
            .collect();
        assert_eq!(ref_fields.len(), 2);
        assert_eq!(ref_fields[0].display_text, "Fig. 1");
        assert_eq!(ref_fields[1].display_text, "Fig. 2");
        assert_eq!(
            idx.paragraphs[0].final_text,
            "See Fig. 1a and Fig. 2a–c, plus Figs. 2–5, Figs. 2, 4, and 7, and Figs. 1a and 2b."
        );
        // Ensure 'a' and 'a–c' sit in normal runs right after fldChar end (outside the REF field)
        assert!(
            linked.contains(r#"<w:fldChar w:fldCharType="end"/></w:r><w:r>"#)
                && linked.contains(r#"<w:t xml:space="preserve">a and </w:t></w:r>"#)
                && linked.contains(r#"<w:t>a–c, plus Figs. 2–5"#)
        );

        // Deleting Fig. 1 renumbers Fig. 2 -> Fig. 1 inside the REF field while preserving 'a–c' outside!
        let (reordered, rrep) =
            reorder_figures(&linked, FigureScope::Main, None, &[1], &default_opts(false)).unwrap();
        verify_well_formed_xml(&reordered).unwrap();
        let idx2 = DocumentIndex::parse(&reordered).unwrap();
        let ref_after: Vec<&FieldSpan> = idx2
            .fields
            .iter()
            .filter(|f| f.instr_text.contains("REF _RefWordxFig2"))
            .collect();
        assert_eq!(ref_after.len(), 1);
        assert_eq!(ref_after[0].display_text, "Fig. 1");
        assert!(idx2.paragraphs[0].final_text.contains("Fig. 1a–c"));
        assert!(rrep
            .sync
            .dangling_refs
            .iter()
            .any(|d| d.reason.contains("_RefWordxFig1")));
    }

    #[test]
    fn reorders_syncs_and_links_tables_across_scopes() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Compare Table 3, Tables 1–3, Tables 1, 2, and 3, Extended Data Table 1, and Table S2.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 | First main.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table 2 | Second main.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table 3 | Third main.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Extended Data Table 1 | ED table.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>ED</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S1 | First supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>S1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S2 | Second supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>S2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#
        );

        let (out, rep) = reorder_tables(
            doc,
            TableScope::Main,
            Some(&[3, 1]),
            &[2],
            &default_opts(true),
        )
        .unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.deleted, vec![2]);
        assert_eq!(rep.sync.tables_detected, 2);
        let idx = DocumentIndex::parse(&out).unwrap();
        let p0 = &idx.paragraphs[0].final_text;
        // Old Table 3 -> slot 1 -> Table 1; old Table 1 -> slot 2 -> Table 2; old Table 2 -> deleted
        assert!(p0.contains("Compare Table 1"), "got: {p0}");
        assert!(p0.contains("Tables 1–2"), "got: {p0}");
        // Extended Data Table 1 and Table S2 stay untouched
        assert!(p0.contains("Extended Data Table 1"), "got: {p0}");
        assert!(p0.contains("Table S2"), "got: {p0}");
        assert!(rep
            .sync
            .dangling_refs
            .iter()
            .any(|d| d.missing_number == Some(2)));

        // Link Supplementary tables (`Table SN`) and verify Table S1a splitting & sync
        let supp_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>See Table S1a, Table S2, and Tables S1–S3.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table S1 | First supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S2 | Second supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Table S3 | Third supp.</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#
        );
        let (linked_s, link_rep) = link_table_xrefs(supp_doc, TableScope::Supplementary).unwrap();
        verify_well_formed_xml(&linked_s).unwrap();
        assert_eq!(link_rep.captions_linked, 3);
        assert_eq!(link_rep.prose_refs_linked, 2);

        let (reordered_s, rrep_s) = reorder_tables(
            &linked_s,
            TableScope::Supplementary,
            None,
            &[1],
            &default_opts(false),
        )
        .unwrap();
        verify_well_formed_xml(&reordered_s).unwrap();
        let idx_s = DocumentIndex::parse(&reordered_s).unwrap();
        let p0_s = &idx_s.paragraphs[0].final_text;
        assert!(p0_s.contains("Table S1,"), "got: {p0_s}");
        assert!(p0_s.contains("Tables S1–S2"), "got: {p0_s}");
        assert!(rrep_s
            .sync
            .dangling_refs
            .iter()
            .any(|d| d.reason.contains("_RefWordxSuppTbl1")));
    }

    #[test]
    fn syncs_and_links_eqarr_and_caption_equations_with_dangling_detection() {
        let eq1 = r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/></m:eqArrPr><m:e><m:r><m:t>E=mc</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:dPr/><m:e><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>1</m:t></m:r></m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        let eq3 = r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/></m:eqArrPr><m:e><m:r><m:t>F=ma</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:dPr/><m:e><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>3</m:t></m:r></m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        // Suppose Eq. 2 was deleted, leaving Eq. 1 (#(1)), Eq. 3 (#(3)), and Equation 4 (caption eq)
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>From Eq. (1), Eq. (2), Eqs. (1)–(3), Eq. (3a), and Equation 4, the balance holds.</w:t></w:r></w:p>"#,
                r#"<w:p>{eq1}</w:p>"#,
                r#"<w:p>{eq3}</w:p>"#,
                r#"<w:p><w:r><w:t>Equation 4 | Conservation of momentum.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            eq1 = eq1,
            eq3 = eq3,
        );

        let (synced, rep) = sync_equations_auto(&doc, &default_opts(true)).unwrap();
        verify_well_formed_xml(&synced).unwrap();
        assert_eq!(rep.equations_detected, 3);
        assert_eq!(rep.eq_arr_updated, 1); // #(3) -> #(2)
        assert_eq!(rep.number_mapping, vec![(1, 1), (3, 2), (4, 3)]);
        // Verify <m:oMathPara> / <m:oMath> was NEVER wrapped in <w:ins>/<w:del>
        let idx = DocumentIndex::parse(&synced).unwrap();
        assert!(idx.math_spans.iter().all(|m| !m.wrapped_in_revision));
        // Verify #(3) became #(2)
        let blocks_after = detect_equation_blocks(&synced, &idx).unwrap();
        assert_eq!(blocks_after.iter().map(|b| b.number).collect::<Vec<_>>(), vec![1, 2, 3]);

        let p0 = &idx.paragraphs[0].final_text;
        assert!(p0.contains("Eqs. (1)–(2)"), "got: {p0}");
        assert!(p0.contains("Eq. (2a)"), "got: {p0}");
        assert!(p0.contains("Equation 3"), "got: {p0}");
        assert!(idx.paragraphs[3].final_text.starts_with("Equation 3 | "));
        // Missing Eq. (2) reported in dangling_refs (both standalone and inside Eqs. (1)–(3))
        assert!(rep
            .dangling_refs
            .iter()
            .any(|d| d.missing_number == Some(2)));

        // Now link equations with bookmarks + SEQ + REF
        let clean_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>See Eq. (1), Eq. (2), Equation 3a, and Eqs. (1)–(3).</w:t></w:r></w:p>"#,
                r#"<w:p>{eq1}</w:p>"#,
                r#"<w:p>{eq2}</w:p>"#,
                r#"<w:p><w:r><w:t>Equation 3 | Energy conservation.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            eq1 = eq1,
            eq2 = eq3.replace("<m:t>3</m:t>", "<m:t>2</m:t>"),
        );

        let (linked, lrep) = link_equation_xrefs(&clean_doc).unwrap();
        verify_well_formed_xml(&linked).unwrap();
        assert_eq!(lrep.equations_linked, 3);
        assert_eq!(lrep.prose_refs_linked, 3);
        let idx_l = DocumentIndex::parse(&linked).unwrap();
        assert!(idx_l.math_spans.iter().all(|m| !m.wrapped_in_revision));
        let xrefs = list_xrefs(&idx_l);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "SEQ").count(), 1);
        assert_eq!(xrefs.iter().filter(|x| x.kind == "REF").count(), 3);
        assert!(xrefs.iter().all(|x| !x.broken));

        // Simulate deleting Eq. (1) paragraph and running sync_equations_auto:
        // Eq. (2) <m:eqArr> becomes #(1), REF _RefWordxEq2 updates to "Eq. (1)",
        // Equation 3 SEQ becomes 2 and REF _RefWordxEq3 updates to "Equation 2",
        // and REF _RefWordxEq1 is flagged broken!
        let p1_span = idx_l.paragraphs[1].span;
        let mut del_patch = PatchSet::new();
        del_patch.delete(p1_span);
        let after_del = del_patch.apply(&linked).unwrap();
        let (synced2, rep2) = sync_equations_auto(&after_del, &default_opts(false)).unwrap();
        verify_well_formed_xml(&synced2).unwrap();
        let idx_s2 = DocumentIndex::parse(&synced2).unwrap();
        assert!(
            idx_s2.paragraphs[0].final_text.contains("Eq. (1), Eq. (1), Equation 2a"),
            "got: {}",
            idx_s2.paragraphs[0].final_text
        );
        assert!(rep2
            .dangling_refs
            .iter()
            .any(|d| d.reason.contains("_RefWordxEq1")));
    }
}
