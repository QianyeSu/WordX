use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, escape_xml_attr, verify_well_formed_xml};

use crate::ReviewError;
use crate::accept::{strip_comment_entries_from_content_types, strip_comment_entries_from_rels};
use crate::layout::{SectPrSlot, find_body_bounds, find_body_section_slots};
use crate::merge::{MergePackageRead, MergePackageWrite, parse_rels};
use crate::sanitize::{
    audit_media_references, prune_content_type_overrides_for_parts, prune_unused_media_rels_in_xml,
    resolve_rel_target, scan_tag_attributes,
};
use crate::styles::resolve_style_id;

/// Target split granularity when splitting a `.docx` structurally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitByKind {
    Heading1,
    Heading2,
    Section,
}

impl SplitByKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "heading1" | "heading-1" | "heading_1" | "h1" => Ok(Self::Heading1),
            "heading2" | "heading-2" | "heading_2" | "h2" => Ok(Self::Heading2),
            "section" | "sect" | "sections" => Ok(Self::Section),
            other => Err(ReviewError::Edit(format!(
                "unknown split mode '{other}' (expected heading1|heading2|section)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heading1 => "heading1",
            Self::Heading2 => "heading2",
            Self::Section => "section",
        }
    }
}

/// Inclusive paragraph index range `start..=end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParaRangeSpec {
    pub start: usize,
    pub end: usize,
}

/// Parses comma-separated inclusive paragraph ranges such as `"p0..p15,p16..p40"`.
pub fn parse_para_ranges(raw: &str, total_paras: usize) -> Result<Vec<ParaRangeSpec>, ReviewError> {
    if total_paras == 0 {
        return Err(ReviewError::Edit(
            "cannot split document with 0 paragraphs using --ranges".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ReviewError::Edit(
            "expected non-empty comma-separated --ranges specification (e.g. p0..p15,p16..p40)"
                .to_string(),
        ));
    }

    let mut out = Vec::new();
    for token in trimmed.split(',') {
        let part = token.trim();
        if part.is_empty() {
            return Err(ReviewError::Edit(format!(
                "empty range segment in --ranges '{raw}'"
            )));
        }
        let (start, end) = if let Some((a, b)) = part.split_once("..") {
            let s = if a.trim().is_empty() {
                0
            } else {
                parse_para_token(a)?
            };
            let e = if b.trim().is_empty() {
                total_paras - 1
            } else {
                parse_para_token(b)?
            };
            (s, e)
        } else {
            let single = parse_para_token(part)?;
            (single, single)
        };
        if start > end {
            return Err(ReviewError::Edit(format!(
                "invalid paragraph range '{part}': start p{start} > end p{end}"
            )));
        }
        if end >= total_paras {
            return Err(ReviewError::Edit(format!(
                "paragraph range '{part}' exceeds document paragraph count ({total_paras} paragraphs: p0..p{})",
                total_paras - 1
            )));
        }
        out.push(ParaRangeSpec { start, end });
    }
    Ok(out)
}

fn parse_para_token(raw: &str) -> Result<usize, ReviewError> {
    let cleaned = raw
        .trim()
        .strip_prefix('p')
        .or_else(|| raw.trim().strip_prefix('P'))
        .unwrap_or_else(|| raw.trim());
    cleaned
        .parse::<usize>()
        .map_err(|_| ReviewError::Edit(format!("invalid paragraph index '{raw}'")))
}

/// Read-write package target produced for each split `.docx` slice.
pub trait SplitPackageWrite: MergePackageWrite {
    fn remove_part(&mut self, name: &str);

    fn part_size(&self, _name: &str) -> Option<u64> {
        None
    }
}

/// Configuration controlling how a `.docx` package is split.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitOptions {
    pub by: Option<SplitByKind>,
    pub ranges: Option<String>,
    pub prefix: String,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self {
            by: Some(SplitByKind::Heading1),
            ranges: None,
            prefix: "part".to_string(),
        }
    }
}

/// Per-slice summary inside [`SplitReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitSliceInfo {
    pub index: usize,
    pub label: String,
    pub slug: String,
    pub file_name: String,
    pub para_start: Option<usize>,
    pub para_end: Option<usize>,
    pub para_count: usize,
    pub body_elements: usize,
    pub footnotes_kept: usize,
    pub endnotes_kept: usize,
    pub comments_kept: usize,
    pub headers_footers_pruned: usize,
    pub pruned_media_parts: Vec<String>,
    pub pruned_media_bytes: u64,
}

/// Aggregate result returned by [`split_package`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitReport {
    pub mode: String,
    pub prefix: String,
    pub total_paragraphs: usize,
    pub chunks_created: usize,
    pub total_pruned_media_parts: usize,
    pub total_pruned_media_bytes: u64,
    pub slices: Vec<SplitSliceInfo>,
}

/// One generated `.docx` package paired with its [`SplitSliceInfo`].
pub struct SplitSliceOutput<W> {
    pub info: SplitSliceInfo,
    pub package: W,
}

#[derive(Debug, Clone)]
struct BodyChild {
    span: ByteSpan,
    is_para: bool,
    para_range: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
struct PlannedChunk {
    start_child: usize,
    end_child: usize,
    label: String,
    slug: String,
    para_start: Option<usize>,
    para_end: Option<usize>,
    para_count: usize,
}

#[derive(Debug, Clone)]
struct StyleHeadingMeta {
    style_id: String,
    name: Option<String>,
    outline_lvl: Option<Option<u8>>,
    based_on: Option<String>,
}

/// Splits `source` into standalone `.docx` packages by structural boundary (`--by`) or
/// explicit inclusive paragraph ranges (`--ranges`), stripping dangling cross-boundary bookmarks,
/// filtering footnotes/endnotes/comments, pruning unreferenced headers/footers and media, and
/// preserving root `<w:document>` namespaces, styles, themes, numbering, settings, and `docProps/*`.
pub fn split_package<S, W, F>(
    source: &S,
    opts: &SplitOptions,
    mut make_target: F,
) -> Result<(SplitReport, Vec<SplitSliceOutput<W>>), ReviewError>
where
    S: MergePackageRead,
    W: SplitPackageWrite,
    F: FnMut() -> Result<W, ReviewError>,
{
    if opts.by.is_some() && opts.ranges.is_some() {
        return Err(ReviewError::Edit(
            "cannot specify both --by and --ranges".to_string(),
        ));
    }
    let effective_by = if opts.ranges.is_none() {
        Some(opts.by.unwrap_or(SplitByKind::Heading1))
    } else {
        None
    };

    let doc_xml = source.read_part_string("word/document.xml")?;
    let styles_xml = if source.has_part("word/styles.xml") {
        Some(source.read_part_string("word/styles.xml")?)
    } else {
        None
    };

    let (body_open_end, body_close_start) = find_body_bounds(&doc_xml).ok_or_else(|| {
        ReviewError::Xml("missing <w:body>...</w:body> in word/document.xml".to_string())
    })?;
    let doc_index = DocumentIndex::parse(&doc_xml)?;
    let sect_slots = find_body_section_slots(&doc_xml)?;
    let children = parse_body_children(&doc_xml, body_open_end, body_close_start, &doc_index)?;
    if children.is_empty() {
        return Err(ReviewError::Edit(
            "document <w:body> contains no body elements to split".to_string(),
        ));
    }

    let style_headings = build_heading_level_map(styles_xml.as_deref())?;
    let prefix = sanitize_prefix(&opts.prefix);
    let mode_label = match (&opts.ranges, effective_by) {
        (Some(r), _) => format!("ranges:{r}"),
        (None, Some(by)) => by.as_str().to_string(),
        (None, None) => "heading1".to_string(),
    };

    let planned = if let Some(ref ranges_raw) = opts.ranges {
        let specs = parse_para_ranges(ranges_raw, doc_index.paragraphs.len())?;
        plan_by_ranges(&children, &specs)?
    } else {
        match effective_by.unwrap_or(SplitByKind::Heading1) {
            SplitByKind::Heading1 => {
                plan_by_heading(&doc_xml, &children, &doc_index, &style_headings, 1)
            }
            SplitByKind::Heading2 => {
                plan_by_heading(&doc_xml, &children, &doc_index, &style_headings, 2)
            }
            SplitByKind::Section => plan_by_section(&children, &sect_slots),
        }
    };

    if planned.is_empty() {
        return Err(ReviewError::Edit(
            "no split chunks produced from document".to_string(),
        ));
    }

    let source_ranged_comment_ids = collect_ranged_comment_ids(&doc_xml);
    let width = if planned.len() >= 100 { 3 } else { 2 };
    let mut outputs = Vec::with_capacity(planned.len());
    let mut slice_infos = Vec::with_capacity(planned.len());
    let mut total_pruned_media_parts = 0usize;
    let mut total_pruned_media_bytes = 0u64;

    for (idx, chunk) in planned.iter().enumerate() {
        let num = idx + 1;
        let file_name = if chunk.slug.is_empty() {
            format!("{prefix}_{num:0width$}.docx")
        } else {
            format!("{prefix}_{num:0width$}_{}.docx", chunk.slug)
        };

        let slice_doc_xml = build_slice_document_xml(
            &doc_xml,
            body_open_end,
            body_close_start,
            &children,
            &sect_slots,
            &source_ranged_comment_ids,
            chunk.start_child,
            chunk.end_child,
        )?;

        let mut target = make_target()?;
        target.set_part_string("word/document.xml", &slice_doc_xml);

        let prune_rep = prune_slice_package(&mut target, &slice_doc_xml)?;
        total_pruned_media_parts += prune_rep.pruned_media_parts.len();
        total_pruned_media_bytes =
            total_pruned_media_bytes.saturating_add(prune_rep.pruned_media_bytes);

        let info = SplitSliceInfo {
            index: idx,
            label: chunk.label.clone(),
            slug: chunk.slug.clone(),
            file_name,
            para_start: chunk.para_start,
            para_end: chunk.para_end,
            para_count: chunk.para_count,
            body_elements: chunk.end_child - chunk.start_child + 1,
            footnotes_kept: prune_rep.footnotes_kept,
            endnotes_kept: prune_rep.endnotes_kept,
            comments_kept: prune_rep.comments_kept,
            headers_footers_pruned: prune_rep.headers_footers_pruned,
            pruned_media_parts: prune_rep.pruned_media_parts,
            pruned_media_bytes: prune_rep.pruned_media_bytes,
        };
        slice_infos.push(info.clone());
        outputs.push(SplitSliceOutput {
            info,
            package: target,
        });
    }

    let report = SplitReport {
        mode: mode_label,
        prefix,
        total_paragraphs: doc_index.paragraphs.len(),
        chunks_created: outputs.len(),
        total_pruned_media_parts,
        total_pruned_media_bytes,
        slices: slice_infos,
    };

    Ok((report, outputs))
}

fn parse_body_children(
    doc_xml: &str,
    body_open_end: usize,
    body_close_start: usize,
    doc_index: &DocumentIndex,
) -> Result<Vec<BodyChild>, ReviewError> {
    let body_inner = &doc_xml[body_open_end..body_close_start];
    let mut reader = Reader::from_str(body_inner);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut cur_start = 0usize;
    let mut cur_is_para = false;
    let mut cur_is_sect_pr = false;
    let mut raw_children: Vec<(ByteSpan, bool)> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 {
                    cur_start = body_open_end + ev_start;
                    let qn = e.name();
                    cur_is_para = qn.as_ref() == "w:p";
                    cur_is_sect_pr = qn.as_ref() == "w:sectPr";
                }
                depth += 1;
            }
            Event::End(_) => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 && !cur_is_sect_pr {
                        raw_children.push((
                            ByteSpan {
                                start: cur_start,
                                end: body_open_end + ev_end,
                            },
                            cur_is_para,
                        ));
                    }
                }
            }
            Event::Empty(ref e) if depth == 0 => {
                let qn = e.name();
                if qn.as_ref() != "w:sectPr" {
                    raw_children.push((
                        ByteSpan {
                            start: body_open_end + ev_start,
                            end: body_open_end + ev_end,
                        },
                        qn.as_ref() == "w:p",
                    ));
                }
            }
            _ => {}
        }
    }

    // Two-pointer assignment of DocumentIndex paragraphs to enclosing top-level body children.
    let mut out = Vec::with_capacity(raw_children.len());
    let mut p_cursor = 0usize;
    let paras = &doc_index.paragraphs;
    for (span, is_para) in raw_children {
        while p_cursor < paras.len() && paras[p_cursor].span.end <= span.start {
            p_cursor += 1;
        }
        let mut first_p = None;
        let mut last_p = None;
        let mut scan = p_cursor;
        while scan < paras.len()
            && paras[scan].span.start >= span.start
            && paras[scan].span.end <= span.end
        {
            if first_p.is_none() {
                first_p = Some(paras[scan].index);
            }
            last_p = Some(paras[scan].index);
            scan += 1;
        }
        p_cursor = scan;
        let para_range = match (first_p, last_p) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        };
        out.push(BodyChild {
            span,
            is_para,
            para_range,
        });
    }
    Ok(out)
}

fn infer_explicit_heading_level(raw: &str) -> Option<u8> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("heading")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    if let Some(rest) = trimmed.strip_prefix("标题")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    None
}

fn extract_inline_outline_lvl_override(para_xml: &str) -> Option<Option<u8>> {
    if !para_xml.contains("outlineLvl") {
        return None;
    }
    let mut reader = Reader::from_str(para_xml);
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut sect_pr_change_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:txbxContent" if fallback_depth == 0 => txbx_depth += 1,
                "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => del_depth += 1,
                "w:pPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    ppr_change_depth += 1;
                }
                "w:sectPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    sect_pr_change_depth += 1;
                }
                _ if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || ppr_change_depth > 0
                    || sect_pr_change_depth > 0 => {}
                "w:p" => p_depth += 1,
                "w:pPr" if p_depth == 1 => ppr_depth += 1,
                "w:outlineLvl" if p_depth == 1 && ppr_depth == 1 => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            if let Ok(v) = a.value.trim().parse::<u8>() {
                                return Some(if v <= 8 { Some(v + 1) } else { None });
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                    && p_depth == 1
                    && ppr_depth == 1
                    && e.name().as_ref() == "w:outlineLvl" =>
            {
                for a in e.attributes().flatten() {
                    if a.key.as_ref() == "w:val" {
                        if let Ok(v) = a.value.trim().parse::<u8>() {
                            return Some(if v <= 8 { Some(v + 1) } else { None });
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:txbxContent" if fallback_depth == 0 => txbx_depth = txbx_depth.saturating_sub(1),
                "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => {
                    del_depth = del_depth.saturating_sub(1);
                }
                "w:pPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    ppr_change_depth = ppr_change_depth.saturating_sub(1);
                }
                "w:sectPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    sect_pr_change_depth = sect_pr_change_depth.saturating_sub(1);
                }
                _ if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || ppr_change_depth > 0
                    || sect_pr_change_depth > 0 => {}
                "w:pPr" if p_depth == 1 && ppr_depth > 0 => {
                    ppr_depth -= 1;
                    if ppr_depth == 0 {
                        break;
                    }
                }
                "w:p" => p_depth = p_depth.saturating_sub(1),
                _ => {}
            },
            _ => {}
        }
    }
    None
}

fn build_heading_level_map(
    styles_xml: Option<&str>,
) -> Result<HashMap<String, Option<u8>>, ReviewError> {
    let mut resolved_map: HashMap<String, Option<u8>> = HashMap::new();
    let Some(sxml) = styles_xml else {
        return Ok(resolved_map);
    };

    // Include explicit alias resolution for Heading 1 & Heading 2.
    if let Some(h1) = resolve_style_id(sxml, "Heading 1") {
        resolved_map.insert(h1, Some(1));
    }
    if let Some(h2) = resolve_style_id(sxml, "Heading 2") {
        resolved_map.insert(h2, Some(2));
    }

    let mut reader = Reader::from_str(sxml);
    reader.config_mut().trim_text(false);
    let mut metas: Vec<StyleHeadingMeta> = Vec::new();

    let mut cur_id: Option<String> = None;
    let mut cur_name: Option<String> = None;
    let mut cur_outline: Option<Option<u8>> = None;
    let mut cur_based_on: Option<String> = None;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:style" => {
                    let mut is_para = true;
                    let mut style_id = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            "w:type" => is_para = a.value.trim() == "paragraph",
                            "w:styleId" => style_id = Some(a.value.to_string()),
                            _ => {}
                        }
                    }
                    if is_para {
                        cur_id = style_id;
                        cur_name = None;
                        cur_outline = None;
                        cur_based_on = None;
                        ppr_depth = 0;
                        ppr_change_depth = 0;
                    } else {
                        cur_id = None;
                    }
                }
                "w:pPrChange" if cur_id.is_some() => ppr_change_depth += 1,
                _ if ppr_change_depth > 0 => {}
                "w:pPr" if cur_id.is_some() => ppr_depth += 1,
                "w:name" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            cur_name = Some(a.value.to_string());
                        }
                    }
                }
                "w:basedOn" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            cur_based_on = Some(a.value.to_string());
                        }
                    }
                }
                "w:outlineLvl" if cur_id.is_some() && ppr_depth == 1 => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            if let Ok(v) = a.value.trim().parse::<u8>() {
                                cur_outline = Some(if v <= 8 { Some(v + 1) } else { None });
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) if ppr_change_depth == 0 => match e.name().as_ref() {
                "w:name" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            cur_name = Some(a.value.to_string());
                        }
                    }
                }
                "w:basedOn" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            cur_based_on = Some(a.value.to_string());
                        }
                    }
                }
                "w:outlineLvl" if cur_id.is_some() && ppr_depth == 1 => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            if let Ok(v) = a.value.trim().parse::<u8>() {
                                cur_outline = Some(if v <= 8 { Some(v + 1) } else { None });
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "w:pPrChange" if cur_id.is_some() => {
                    ppr_change_depth = ppr_change_depth.saturating_sub(1);
                }
                _ if ppr_change_depth > 0 => {}
                "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                "w:style" => {
                    ppr_depth = 0;
                    ppr_change_depth = 0;
                    if let Some(id) = cur_id.take() {
                        metas.push(StyleHeadingMeta {
                            style_id: id,
                            name: cur_name.take(),
                            outline_lvl: cur_outline.take(),
                            based_on: cur_based_on.take(),
                        });
                    }
                }
                _ => {}
            },
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let by_id: HashMap<&str, &StyleHeadingMeta> =
        metas.iter().map(|m| (m.style_id.as_str(), m)).collect();

    for meta in &metas {
        let resolved = resolve_style_heading_chain(meta.style_id.as_str(), &by_id, &resolved_map);
        if resolved.is_some()
            || meta.outline_lvl.is_some()
            || resolved_map.contains_key(&meta.style_id)
        {
            resolved_map.insert(meta.style_id.clone(), resolved);
        }
    }

    Ok(resolved_map)
}

fn resolve_style_heading_chain(
    start_id: &str,
    by_id: &HashMap<&str, &StyleHeadingMeta>,
    seed_map: &HashMap<String, Option<u8>>,
) -> Option<u8> {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut cur = start_id;
    for _ in 0..16 {
        if !visited.insert(cur) {
            break;
        }
        let Some(meta) = by_id.get(cur) else {
            return seed_map
                .get(cur)
                .copied()
                .unwrap_or_else(|| infer_explicit_heading_level(cur));
        };
        if let Some(outline) = meta.outline_lvl {
            return outline;
        }
        if let Some(lvl) = meta
            .name
            .as_deref()
            .and_then(infer_explicit_heading_level)
            .or_else(|| infer_explicit_heading_level(&meta.style_id))
            .or_else(|| seed_map.get(&meta.style_id).copied().flatten())
        {
            return Some(lvl);
        }
        match meta.based_on.as_deref() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    None
}

fn child_heading_level(
    doc_xml: &str,
    child: &BodyChild,
    doc_index: &DocumentIndex,
    style_headings: &HashMap<String, Option<u8>>,
) -> Option<u8> {
    if !child.is_para {
        return None;
    }
    let (p_idx, _) = child.para_range?;
    let para = doc_index.paragraphs.get(p_idx)?;
    if let Some(inline_override) = extract_inline_outline_lvl_override(child.span.slice(doc_xml)) {
        return inline_override;
    }
    let style_id = para.style.as_deref()?;
    match style_headings.get(style_id) {
        Some(lvl_opt) => *lvl_opt,
        None => infer_explicit_heading_level(style_id),
    }
}

fn chunk_para_bounds(
    children: &[BodyChild],
    start_child: usize,
    end_child: usize,
) -> (Option<usize>, Option<usize>, usize) {
    let mut min_p: Option<usize> = None;
    let mut max_p: Option<usize> = None;
    for c in &children[start_child..=end_child] {
        if let Some((a, b)) = c.para_range {
            min_p = Some(min_p.map_or(a, |m| m.min(a)));
            max_p = Some(max_p.map_or(b, |m| m.max(b)));
        }
    }
    let count = match (min_p, max_p) {
        (Some(a), Some(b)) if b >= a => b - a + 1,
        _ => 0,
    };
    (min_p, max_p, count)
}

fn plan_by_heading(
    doc_xml: &str,
    children: &[BodyChild],
    doc_index: &DocumentIndex,
    style_headings: &HashMap<String, Option<u8>>,
    max_level: u8,
) -> Vec<PlannedChunk> {
    let mut split_starts: Vec<(usize, Option<String>)> = Vec::new();
    let mut cur_start = 0usize;
    let mut cur_heading_text: Option<String> =
        child_heading_level(doc_xml, &children[0], doc_index, style_headings)
            .filter(|&l| l <= max_level)
            .and_then(|_| {
                children[0]
                    .para_range
                    .and_then(|(p, _)| doc_index.paragraphs.get(p))
            })
            .map(|p| p.final_text.trim().to_string());

    for (idx, child) in children.iter().enumerate() {
        let lvl = child_heading_level(doc_xml, child, doc_index, style_headings);
        if let Some(l) = lvl
            && l <= max_level
            && idx > cur_start
        {
            split_starts.push((cur_start, cur_heading_text.take()));
            cur_start = idx;
            cur_heading_text = child
                .para_range
                .and_then(|(p, _)| doc_index.paragraphs.get(p))
                .map(|p| p.final_text.trim().to_string());
        }
    }
    split_starts.push((cur_start, cur_heading_text));

    let mut out = Vec::with_capacity(split_starts.len());
    for (i, (start_child, heading_opt)) in split_starts.iter().enumerate() {
        let end_child = if i + 1 < split_starts.len() {
            split_starts[i + 1].0 - 1
        } else {
            children.len() - 1
        };
        let (para_start, para_end, para_count) =
            chunk_para_bounds(children, *start_child, end_child);
        let fallback_num = i + 1;
        let label = match heading_opt {
            Some(t) if !t.is_empty() => t.clone(),
            _ if i == 0 && split_starts.len() > 1 => "preamble".to_string(),
            _ => format!("part_{fallback_num}"),
        };
        let mut slug = sanitize_slug(&label);
        if slug.is_empty() {
            slug = format!("part_{fallback_num}");
        }
        out.push(PlannedChunk {
            start_child: *start_child,
            end_child,
            label,
            slug,
            para_start,
            para_end,
            para_count,
        });
    }
    out
}

fn plan_by_section(children: &[BodyChild], sect_slots: &[SectPrSlot]) -> Vec<PlannedChunk> {
    let mut break_ends: Vec<usize> = Vec::new();
    for slot in sect_slots {
        if slot.is_body_trailing {
            continue;
        }
        if let Some(c_idx) = children
            .iter()
            .position(|c| c.span.start <= slot.span.start && slot.span.end <= c.span.end)
        {
            if break_ends.last().copied() != Some(c_idx) {
                break_ends.push(c_idx);
            }
        }
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    for end_idx in break_ends {
        if end_idx >= start && end_idx < children.len() {
            ranges.push((start, end_idx));
            start = end_idx + 1;
        }
    }
    if start < children.len() {
        ranges.push((start, children.len() - 1));
    }
    if ranges.is_empty() && !children.is_empty() {
        ranges.push((0, children.len() - 1));
    }

    ranges
        .into_iter()
        .enumerate()
        .map(|(i, (start_child, end_child))| {
            let (para_start, para_end, para_count) =
                chunk_para_bounds(children, start_child, end_child);
            let label = format!("section_{}", i + 1);
            PlannedChunk {
                start_child,
                end_child,
                slug: label.clone(),
                label,
                para_start,
                para_end,
                para_count,
            }
        })
        .collect()
}

fn plan_by_ranges(
    children: &[BodyChild],
    specs: &[ParaRangeSpec],
) -> Result<Vec<PlannedChunk>, ReviewError> {
    let mut out = Vec::with_capacity(specs.len());
    let mut claimed_tables: HashSet<usize> = HashSet::new();
    for spec in specs {
        let mut first_child: Option<usize> = None;
        let mut last_child: Option<usize> = None;
        for (c_idx, child) in children.iter().enumerate() {
            if !child.is_para && claimed_tables.contains(&c_idx) {
                continue;
            }
            if let Some((a, b)) = child.para_range
                && b >= spec.start
                && a <= spec.end
            {
                if first_child.is_none() {
                    first_child = Some(c_idx);
                }
                last_child = Some(c_idx);
            }
        }
        let (Some(start_child), Some(end_child)) = (first_child, last_child) else {
            return Err(ReviewError::Edit(format!(
                "paragraph range p{}..p{} did not match any unclaimed body elements",
                spec.start, spec.end
            )));
        };
        for c_idx in start_child..=end_child {
            if !children[c_idx].is_para {
                claimed_tables.insert(c_idx);
            }
        }
        let (para_start, para_end, para_count) =
            chunk_para_bounds(children, start_child, end_child);
        let label = format!("p{}-p{}", spec.start, spec.end);
        out.push(PlannedChunk {
            start_child,
            end_child,
            slug: label.clone(),
            label,
            para_start,
            para_end,
            para_count,
        });
    }
    Ok(out)
}

fn collect_ranged_comment_ids(doc_xml: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth == 0
                    && matches!(
                        e.name().as_ref(),
                        "w:commentRangeStart" | "w:commentRangeEnd"
                    )
                    && let Some(id) = read_attr_str(e, "w:id")
                {
                    ids.insert(id);
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth == 0
                    && matches!(
                        e.name().as_ref(),
                        "w:commentRangeStart" | "w:commentRangeEnd"
                    )
                    && let Some(id) = read_attr_str(e, "w:id")
                {
                    ids.insert(id);
                }
            }
            Ok(Event::End(ref e)) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
    ids
}

fn collect_sect_hf_refs(sect_xml: &str) -> Vec<((&'static str, String), String)> {
    let mut out = Vec::new();
    let mut reader = Reader::from_str(sect_xml);
    reader.config_mut().trim_text(false);
    let mut sect_change_depth = 0usize;
    let mut cur_start = 0usize;
    let mut cur_key: Option<(&'static str, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "w:sectPrChange" {
                    sect_change_depth += 1;
                } else if sect_change_depth == 0
                    && matches!(qn.as_ref(), "w:headerReference" | "w:footerReference")
                {
                    let kind = if qn.as_ref() == "w:headerReference" {
                        "w:headerReference"
                    } else {
                        "w:footerReference"
                    };
                    let htype = read_attr_str(e, "w:type").unwrap_or_else(|| "default".to_string());
                    cur_start = ev_start;
                    cur_key = Some((kind, htype));
                }
            }
            Event::Empty(ref e) if sect_change_depth == 0 => {
                let qn = e.name();
                if matches!(qn.as_ref(), "w:headerReference" | "w:footerReference") {
                    let kind = if qn.as_ref() == "w:headerReference" {
                        "w:headerReference"
                    } else {
                        "w:footerReference"
                    };
                    let htype = read_attr_str(e, "w:type").unwrap_or_else(|| "default".to_string());
                    out.push(((kind, htype), sect_xml[ev_start..ev_end].to_string()));
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "w:sectPrChange" {
                    sect_change_depth = sect_change_depth.saturating_sub(1);
                } else if sect_change_depth == 0
                    && matches!(qn.as_ref(), "w:headerReference" | "w:footerReference")
                    && let Some(key) = cur_key.take()
                {
                    out.push((key, sect_xml[cur_start..ev_end].to_string()));
                }
            }
            _ => {}
        }
    }
    out
}

fn build_effective_sect_pr_xml(
    source_doc_xml: &str,
    sect_slots: &[SectPrSlot],
    active_idx: usize,
) -> String {
    let active_xml = sect_slots[active_idx].span.slice(source_doc_xml);
    if active_idx == 0 {
        return active_xml.to_string();
    }
    let mut inherited: BTreeMap<(&'static str, String), String> = BTreeMap::new();
    for slot in &sect_slots[..active_idx] {
        for (k, raw) in collect_sect_hf_refs(slot.span.slice(source_doc_xml)) {
            inherited.insert(k, raw);
        }
    }
    if inherited.is_empty() {
        return active_xml.to_string();
    }
    let present: HashSet<(&'static str, String)> = collect_sect_hf_refs(active_xml)
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    let missing_xml: String = inherited
        .into_iter()
        .filter(|(k, _)| !present.contains(k))
        .map(|(_, raw)| raw)
        .collect();
    if missing_xml.is_empty() {
        return active_xml.to_string();
    }
    let trimmed = active_xml.trim_end();
    if let Some(prefix) = trimmed.strip_suffix("/>") {
        format!("{prefix}>{missing_xml}</w:sectPr>")
    } else if let Some(gt) = active_xml.find('>') {
        format!(
            "{}{missing_xml}{}",
            &active_xml[..=gt],
            &active_xml[gt + 1..]
        )
    } else {
        active_xml.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_slice_document_xml(
    source_doc_xml: &str,
    body_open_end: usize,
    body_close_start: usize,
    children: &[BodyChild],
    sect_slots: &[SectPrSlot],
    source_ranged_comment_ids: &HashSet<String>,
    start_child: usize,
    end_child: usize,
) -> Result<String, ReviewError> {
    let end_span = children[end_child].span;

    // Find the section properties slot that governs the final element of this slice.
    // Using end_span.start guarantees an inline <w:pPr><w:sectPr> preceding a textbox
    // inside the same paragraph is matched instead of skipped.
    let active_idx = sect_slots
        .iter()
        .position(|s| s.span.start >= end_span.start)
        .or_else(|| sect_slots.len().checked_sub(1));

    let mut body_buf = String::new();
    for idx in start_child..=end_child {
        let span = children[idx].span;
        let raw = &source_doc_xml[span.start..span.end];
        let mut child_patches = PatchSet::new();
        for (slot_idx, slot) in sect_slots.iter().enumerate() {
            if slot.is_body_trailing || slot.span.start < span.start || slot.span.end > span.end {
                continue;
            }
            let rel_span = ByteSpan {
                start: slot.span.start - span.start,
                end: slot.span.end - span.start,
            };
            if idx == end_child && Some(slot_idx) == active_idx {
                child_patches.delete(rel_span);
            } else if slot_idx > 0 {
                let effective = build_effective_sect_pr_xml(source_doc_xml, sect_slots, slot_idx);
                if effective != slot.span.slice(source_doc_xml) {
                    child_patches.replace(rel_span, effective);
                }
            }
        }
        if child_patches.is_empty() {
            body_buf.push_str(raw);
        } else {
            body_buf.push_str(&child_patches.apply(raw)?);
        }
    }

    if let Some(a_idx) = active_idx {
        body_buf.push_str(&build_effective_sect_pr_xml(
            source_doc_xml,
            sect_slots,
            a_idx,
        ));
    }

    let mut assembled = String::with_capacity(
        body_open_end + body_buf.len() + (source_doc_xml.len() - body_close_start),
    );
    assembled.push_str(&source_doc_xml[..body_open_end]);
    assembled.push_str(&body_buf);
    assembled.push_str(&source_doc_xml[body_close_start..]);

    let cleaned = strip_dangling_cross_boundary_markers(&assembled, source_ranged_comment_ids)?;
    let repaired = repair_cross_boundary_complex_fields(&cleaned)?;
    verify_well_formed_xml(&repaired)?;
    Ok(repaired)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrossMarkerKind {
    BmStart,
    BmEnd,
    CmStart,
    CmEnd,
}

impl CrossMarkerKind {
    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "w:bookmarkStart" => Some(Self::BmStart),
            "w:bookmarkEnd" => Some(Self::BmEnd),
            "w:commentRangeStart" => Some(Self::CmStart),
            "w:commentRangeEnd" => Some(Self::CmEnd),
            _ => None,
        }
    }

    fn tag_name(self) -> &'static str {
        match self {
            Self::BmStart => "w:bookmarkStart",
            Self::BmEnd => "w:bookmarkEnd",
            Self::CmStart => "w:commentRangeStart",
            Self::CmEnd => "w:commentRangeEnd",
        }
    }
}

fn extract_marker_kind_and_id(
    e: &quick_xml::events::BytesStart<'_>,
) -> Option<(CrossMarkerKind, String)> {
    let kind = CrossMarkerKind::from_tag(e.name().as_ref())?;
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:id" {
            let id = attr.value.to_string();
            if !id.is_empty() {
                return Some((kind, id));
            }
            break;
        }
    }
    None
}

fn push_marker_span(
    kind: CrossMarkerKind,
    id: String,
    span: ByteSpan,
    bm_starts: &mut HashMap<String, Vec<ByteSpan>>,
    bm_ends: &mut HashMap<String, Vec<ByteSpan>>,
    cm_starts: &mut HashMap<String, Vec<ByteSpan>>,
    cm_ends: &mut HashMap<String, Vec<ByteSpan>>,
) {
    let target_map = match kind {
        CrossMarkerKind::BmStart => bm_starts,
        CrossMarkerKind::BmEnd => bm_ends,
        CrossMarkerKind::CmStart => cm_starts,
        CrossMarkerKind::CmEnd => cm_ends,
    };
    target_map.entry(id).or_default().push(span);
}

/// Removes unpaired `<w:bookmarkStart>` / `<w:bookmarkEnd>` and unpaired
/// `<w:commentRangeStart>` / `<w:commentRangeEnd>` tags caused by slicing across paragraphs,
/// strips orphaned `<w:commentReference>` markers belonging to broken cross-boundary comments,
/// and restores missing `<w:commentReference>` for intact ranges whose reference fell into another slice.
fn strip_dangling_cross_boundary_markers(
    doc_xml: &str,
    source_ranged_comment_ids: &HashSet<String>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut bm_starts: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut bm_ends: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut cm_starts: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut cm_ends: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut cm_ref_ids: HashSet<String> = HashSet::new();
    let mut open_markers: Vec<(CrossMarkerKind, String, usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut fallback_depth = 0usize;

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
                let qn_str = qn.as_ref();
                if qn_str == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                depth += 1;
                if qn_str == "w:commentReference"
                    && let Some(cid) = read_attr_str(e, "w:id")
                {
                    cm_ref_ids.insert(cid);
                }
                if let Some((kind, id)) = extract_marker_kind_and_id(e) {
                    open_markers.push((kind, id, ev_start, depth));
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qn_str = qn.as_ref();
                if qn_str == "w:commentReference" {
                    if let Some(cid) = read_attr_str(e, "w:id") {
                        cm_ref_ids.insert(cid);
                    }
                    continue;
                }
                if let Some((kind, id)) = extract_marker_kind_and_id(e) {
                    push_marker_span(
                        kind,
                        id,
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        &mut bm_starts,
                        &mut bm_ends,
                        &mut cm_starts,
                        &mut cm_ends,
                    );
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qn_str = qn.as_ref();
                if qn_str == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                let closing_depth = depth;
                depth = depth.saturating_sub(1);

                if let Some(pos) = open_markers
                    .iter()
                    .rposition(|(k, _, _, d)| *d == closing_depth && k.tag_name() == qn_str)
                {
                    let (kind, id, start, _) = open_markers.remove(pos);
                    push_marker_span(
                        kind,
                        id,
                        ByteSpan { start, end: ev_end },
                        &mut bm_starts,
                        &mut bm_ends,
                        &mut cm_starts,
                        &mut cm_ends,
                    );
                }
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    collect_unpaired_spans(&bm_starts, &bm_ends, &mut patches);
    collect_unpaired_spans(&cm_starts, &cm_ends, &mut patches);

    let mut broken_cids: HashSet<String> = HashSet::new();
    for id in cm_starts.keys() {
        if !cm_ends.contains_key(id) {
            broken_cids.insert(id.clone());
        }
    }
    for id in cm_ends.keys() {
        if !cm_starts.contains_key(id) {
            broken_cids.insert(id.clone());
        }
    }
    for id in source_ranged_comment_ids {
        if !cm_starts.contains_key(id) && !cm_ends.contains_key(id) {
            broken_cids.insert(id.clone());
        }
    }

    if !broken_cids.is_empty() {
        let mut r_reader = Reader::from_str(doc_xml);
        r_reader.config_mut().trim_text(false);
        let mut fb = 0usize;
        let mut in_run = false;
        let mut r_start = 0usize;
        let mut r_child = 0usize;
        let mut r_has_other = false;
        let mut r_broken_spans: Vec<ByteSpan> = Vec::new();
        let mut r_has_kept_ref = false;
        let mut open_ref: Option<(String, usize)> = None;

        loop {
            let ev_s = r_reader.buffer_position() as usize;
            let ev = r_reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?;
            let ev_e = r_reader.buffer_position() as usize;
            match ev {
                Event::Eof => break,
                Event::Start(ref e) => {
                    let qn = e.name();
                    let qn_s = qn.as_ref();
                    if qn_s == "mc:Fallback" {
                        fb += 1;
                        continue;
                    }
                    if fb > 0 {
                        continue;
                    }
                    if !in_run && qn_s == "w:r" {
                        in_run = true;
                        r_start = ev_s;
                        r_child = 0;
                        r_has_other = false;
                        r_broken_spans.clear();
                        r_has_kept_ref = false;
                    } else if in_run {
                        if r_child == 0 && qn_s == "w:commentReference" {
                            open_ref = Some((read_attr_str(e, "w:id").unwrap_or_default(), ev_s));
                        } else if r_child == 0 && qn_s != "w:rPr" {
                            r_has_other = true;
                        }
                        r_child += 1;
                    } else if qn_s == "w:commentReference" {
                        open_ref = Some((read_attr_str(e, "w:id").unwrap_or_default(), ev_s));
                    }
                }
                Event::Empty(ref e) if fb == 0 => {
                    let qn = e.name();
                    let qn_s = qn.as_ref();
                    if qn_s == "w:commentReference" {
                        let cid = read_attr_str(e, "w:id").unwrap_or_default();
                        let sp = ByteSpan {
                            start: ev_s,
                            end: ev_e,
                        };
                        if broken_cids.contains(&cid) {
                            if in_run {
                                r_broken_spans.push(sp);
                            } else {
                                patches.delete(sp);
                            }
                        } else if in_run {
                            r_has_kept_ref = true;
                        }
                    } else if in_run && r_child == 0 && qn_s != "w:rPr" {
                        r_has_other = true;
                    }
                }
                Event::End(ref e) => {
                    let qn = e.name();
                    let qn_s = qn.as_ref();
                    if qn_s == "mc:Fallback" {
                        fb = fb.saturating_sub(1);
                        continue;
                    }
                    if fb > 0 {
                        continue;
                    }
                    if let Some((cid, os)) = open_ref.take() {
                        if qn_s == "w:commentReference" {
                            let sp = ByteSpan {
                                start: os,
                                end: ev_e,
                            };
                            if broken_cids.contains(&cid) {
                                if in_run {
                                    r_broken_spans.push(sp);
                                } else {
                                    patches.delete(sp);
                                }
                            } else if in_run {
                                r_has_kept_ref = true;
                            }
                            if in_run && r_child > 0 {
                                r_child -= 1;
                            }
                            continue;
                        }
                        open_ref = Some((cid, os));
                    }
                    if in_run && r_child == 0 && qn_s == "w:r" {
                        if !r_broken_spans.is_empty() {
                            if !r_has_other && !r_has_kept_ref {
                                patches.delete(ByteSpan {
                                    start: r_start,
                                    end: ev_e,
                                });
                            } else {
                                for &sp in &r_broken_spans {
                                    patches.delete(sp);
                                }
                            }
                        }
                        in_run = false;
                    } else if in_run && r_child > 0 {
                        r_child -= 1;
                    }
                }
                _ => {}
            }
        }
    }

    // Repair intact comment ranges whose <w:commentReference> was left in another slice.
    for (id, end_spans) in &cm_ends {
        if cm_starts.contains_key(id)
            && !cm_ref_ids.contains(id)
            && let Some(last_end) = end_spans.last()
        {
            patches.insert_at(
                last_end.end,
                format!(
                    r#"<w:r><w:commentReference w:id="{}"/></w:r>"#,
                    escape_xml_attr(id)
                ),
            );
        }
    }

    if patches.is_empty() {
        return Ok(doc_xml.to_string());
    }
    let updated = patches.apply(doc_xml)?;
    Ok(updated)
}

fn is_citation_field_instr(instr: &str) -> bool {
    let trimmed = instr.trim_start();
    let upper = trimmed.to_ascii_uppercase();
    upper.starts_with("ADDIN ZOTERO")
        || upper.starts_with("ADDIN EN.CITE")
        || upper.starts_with("ADDIN MEND")
        || upper.starts_with("ADDIN NOTEEXPRESS")
        || upper.starts_with("ADDIN NE.")
        || upper.starts_with("CITATION")
}

fn strip_orphan_fldchar_in_run(run_xml: &str, run_span: ByteSpan, patches: &mut PatchSet) {
    let mut reader = Reader::from_str(run_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut has_other_content = false;
    let mut fldchar_spans: Vec<ByteSpan> = Vec::new();
    let mut fc_start: Option<usize> = None;

    loop {
        let ev_s = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            return;
        };
        let ev_e = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if depth == 1 {
                    if qn.as_ref() == "w:fldChar" {
                        fc_start = Some(ev_s);
                    } else if qn.as_ref() != "w:rPr" {
                        has_other_content = true;
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1 {
                    if e.name().as_ref() == "w:fldChar" {
                        fldchar_spans.push(ByteSpan {
                            start: run_span.start + ev_s,
                            end: run_span.start + ev_e,
                        });
                    } else if e.name().as_ref() != "w:rPr" {
                        has_other_content = true;
                    }
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 1 && e.name().as_ref() == "w:fldChar" {
                    if let Some(s) = fc_start.take() {
                        fldchar_spans.push(ByteSpan {
                            start: run_span.start + s,
                            end: run_span.start + ev_e,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    if !has_other_content && !fldchar_spans.is_empty() {
        patches.delete(run_span);
    } else {
        for sp in fldchar_spans {
            patches.delete(sp);
        }
    }
}

fn repair_cross_boundary_complex_fields(doc_xml: &str) -> Result<String, ReviewError> {
    let idx = DocumentIndex::parse(doc_xml)?;
    if idx.orphan_fld_chars.is_empty() && idx.fields.iter().all(|f| f.balanced) {
        return Ok(doc_xml.to_string());
    }

    let mut patches = PatchSet::new();
    for f in &idx.fields {
        if f.balanced || is_citation_field_instr(&f.instr_text) {
            continue;
        }
        let target_para = f.para_idx.and_then(|pi| {
            let start_p = idx.paragraphs.get(pi)?;
            if start_p.in_table {
                idx.paragraphs
                    .iter()
                    .rev()
                    .find(|p| {
                        p.table_idx == start_p.table_idx
                            && p.row_idx == start_p.row_idx
                            && p.col_idx == start_p.col_idx
                            && !p.in_textbox
                    })
                    .or(Some(start_p))
            } else if start_p.in_textbox {
                Some(start_p)
            } else {
                idx.paragraphs
                    .iter()
                    .rev()
                    .find(|p| !p.in_table && !p.in_textbox)
                    .or(Some(start_p))
            }
        });
        if let Some(tp) = target_para {
            let p_slice = tp.span.slice(doc_xml);
            let close_suffix = if f.separate_run_span.is_some() {
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
            } else {
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#
            };
            if let Some(close_rel) = p_slice.rfind("</w:p>") {
                patches.insert_at(tp.span.start + close_rel, close_suffix.to_string());
            } else if p_slice.trim_end().ends_with("/>") {
                let trimmed_len = p_slice.trim_end().len();
                patches.replace(
                    ByteSpan {
                        start: tp.span.start + trimmed_len - 2,
                        end: tp.span.start + trimmed_len,
                    },
                    format!(">{close_suffix}</w:p>"),
                );
            }
        }
    }

    for orphan in &idx.orphan_fld_chars {
        if matches!(
            orphan.kind.as_str(),
            "stray_separate" | "duplicate_separate" | "unmatched_end"
        ) {
            strip_orphan_fldchar_in_run(
                orphan.run_span.slice(doc_xml),
                orphan.run_span,
                &mut patches,
            );
        }
    }

    if patches.is_empty() {
        Ok(doc_xml.to_string())
    } else {
        Ok(patches.apply(doc_xml)?)
    }
}

fn collect_unpaired_spans(
    starts: &HashMap<String, Vec<ByteSpan>>,
    ends: &HashMap<String, Vec<ByteSpan>>,
    patches: &mut PatchSet,
) {
    for (id, spans) in starts {
        if !ends.contains_key(id) {
            for &s in spans {
                patches.delete(s);
            }
        }
    }
    for (id, spans) in ends {
        if !starts.contains_key(id) {
            for &s in spans {
                patches.delete(s);
            }
        }
    }
}

#[derive(Debug, Default)]
struct SliceRefUsage {
    footnote_ids: BTreeSet<String>,
    endnote_ids: BTreeSet<String>,
    comment_ids: BTreeSet<String>,
    hdr_ftr_rids: BTreeSet<String>,
    all_rids: BTreeSet<String>,
}

fn collect_slice_ref_usage(doc_xml: &str) -> Result<SliceRefUsage, ReviewError> {
    let mut usage = SliceRefUsage::default();
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;

    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                record_slice_ref(e, &mut usage);
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                record_slice_ref(e, &mut usage);
            }
            Event::End(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
    Ok(usage)
}

fn record_slice_ref(e: &quick_xml::events::BytesStart<'_>, usage: &mut SliceRefUsage) {
    for a in e.attributes().flatten() {
        let key = a.key.as_ref();
        if key.starts_with("r:")
            && matches!(
                key,
                "r:id" | "r:embed" | "r:link" | "r:cs" | "r:dm" | "r:lo" | "r:qs" | "r:pict"
            )
            || key == "o:relid"
        {
            let val = a.value.trim();
            if !val.is_empty() {
                usage.all_rids.insert(val.to_string());
            }
        }
    }
    match e.name().as_ref() {
        "w:footnoteReference" => {
            if let Some(id) = read_attr_str(e, "w:id") {
                usage.footnote_ids.insert(id);
            }
        }
        "w:endnoteReference" => {
            if let Some(id) = read_attr_str(e, "w:id") {
                usage.endnote_ids.insert(id);
            }
        }
        "w:commentReference" | "w:commentRangeStart" | "w:commentRangeEnd" => {
            if let Some(id) = read_attr_str(e, "w:id") {
                usage.comment_ids.insert(id);
            }
        }
        "w:headerReference" | "w:footerReference" => {
            if let Some(rid) = read_attr_str(e, "r:id") {
                usage.hdr_ftr_rids.insert(rid);
            }
        }
        _ => {}
    }
}

fn read_attr_str(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == key {
            let t = a.value.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

#[derive(Debug, Default)]
struct PruneReport {
    footnotes_kept: usize,
    endnotes_kept: usize,
    comments_kept: usize,
    headers_footers_pruned: usize,
    pruned_media_parts: Vec<String>,
    pruned_media_bytes: u64,
}

fn rels_path_for_word_part(part_path: &str) -> Option<String> {
    part_path
        .rsplit_once('/')
        .map(|(dir, file)| format!("{dir}/_rels/{file}.rels"))
}

fn collect_all_referenced_targets_from_rels<W: SplitPackageWrite>(pkg: &W) -> HashSet<String> {
    let mut live_targets = HashSet::new();
    for name in pkg.part_names() {
        if !name.ends_with(".rels") || name == "_rels/.rels" {
            continue;
        }
        let Some(owner_part) = crate::sanitize::source_part_for_rels(&name) else {
            continue;
        };
        let Ok(rels_xml) = pkg.read_part_string(&name) else {
            continue;
        };
        let Ok(rels) = parse_rels(&rels_xml) else {
            continue;
        };
        for r in rels {
            if r.target_mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                || r.target.starts_with('#')
            {
                continue;
            }
            live_targets.insert(resolve_rel_target(&owner_part, &r.target));
        }
    }
    live_targets
}

fn is_prunable_chart_or_embedding_rel(rel_type: &str, resolved_target: &str) -> bool {
    let rt_low = rel_type.to_ascii_lowercase();
    let tgt_low = resolved_target.to_ascii_lowercase();
    rt_low.ends_with("/chart")
        || rt_low.ends_with("/chartcolorstyle")
        || rt_low.ends_with("/chartstyle")
        || rt_low.ends_with("/diagramdata")
        || rt_low.ends_with("/diagramlayout")
        || rt_low.ends_with("/diagramquickstyle")
        || rt_low.ends_with("/diagramcolors")
        || rt_low.ends_with("/package")
        || rt_low.ends_with("/oleobject")
        || tgt_low.starts_with("word/charts/")
        || tgt_low.starts_with("word/diagrams/")
        || tgt_low.starts_with("word/embeddings/")
}

fn prune_slice_package<W: SplitPackageWrite>(
    pkg: &mut W,
    slice_doc_xml: &str,
) -> Result<PruneReport, ReviewError> {
    let mut usage = collect_slice_ref_usage(slice_doc_xml)?;
    let mut rep = PruneReport::default();
    let mut removed_override_parts: BTreeSet<String> = BTreeSet::new();

    // 1. Filter footnotes & endnotes to keep only reserved separators + notes referenced in this slice,
    //    and collect any comment references inside kept notes.
    if pkg.has_part("word/footnotes.xml") {
        let fn_xml = pkg.read_part_string("word/footnotes.xml")?;
        let (updated, kept) = filter_notes_xml(&fn_xml, "w:footnote", &usage.footnote_ids)?;
        rep.footnotes_kept = kept;
        let fn_usage = collect_slice_ref_usage(&updated)?;
        usage.comment_ids.extend(fn_usage.comment_ids);
        if updated != fn_xml {
            pkg.set_part_string("word/footnotes.xml", &updated);
        }
    }
    if pkg.has_part("word/endnotes.xml") {
        let en_xml = pkg.read_part_string("word/endnotes.xml")?;
        let (updated, kept) = filter_notes_xml(&en_xml, "w:endnote", &usage.endnote_ids)?;
        rep.endnotes_kept = kept;
        let en_usage = collect_slice_ref_usage(&updated)?;
        usage.comment_ids.extend(en_usage.comment_ids);
        if updated != en_xml {
            pkg.set_part_string("word/endnotes.xml", &updated);
        }
    }

    // 2. Prune unused header/footer parts & unreferenced charts/diagrams/embeddings from document.xml.rels
    //    (must run before comments & media audits so comments/media in surviving H/F stay and dead chart media go).
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels")?;
        let mut dead_rids = BTreeSet::new();
        let mut dead_hf_targets = BTreeSet::new();
        let mut live_hf_targets = BTreeSet::new();
        let mut dead_obj_targets = BTreeSet::new();
        let mut live_obj_targets = BTreeSet::new();

        for rel in parse_rels(&rels_xml)? {
            if rel
                .target_mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("External"))
            {
                continue;
            }
            let rt_low = rel.rel_type.to_ascii_lowercase();
            let resolved = resolve_rel_target("word/document.xml", &rel.target);
            if rt_low.ends_with("/header") || rt_low.ends_with("/footer") {
                if usage.hdr_ftr_rids.contains(rel.id.trim()) {
                    live_hf_targets.insert(resolved);
                } else {
                    dead_rids.insert(rel.id.trim().to_string());
                    dead_hf_targets.insert(resolved);
                }
            } else if is_prunable_chart_or_embedding_rel(&rel.rel_type, &resolved) {
                if usage.all_rids.contains(rel.id.trim()) {
                    live_obj_targets.insert(resolved);
                } else {
                    dead_rids.insert(rel.id.trim().to_string());
                    dead_obj_targets.insert(resolved);
                }
            }
        }

        if !dead_rids.is_empty() {
            let (updated_rels, _) = prune_unused_media_rels_in_xml(&rels_xml, &dead_rids)?;
            pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);

            for part_path in dead_hf_targets {
                if !live_hf_targets.contains(&part_path) && pkg.has_part(&part_path) {
                    pkg.remove_part(&part_path);
                    removed_override_parts.insert(part_path.clone());
                    rep.headers_footers_pruned += 1;
                    if let Some(rels_part) = rels_path_for_word_part(&part_path)
                        && pkg.has_part(&rels_part)
                    {
                        pkg.remove_part(&rels_part);
                    }
                }
            }

            for part_path in dead_obj_targets {
                if !live_obj_targets.contains(&part_path) && pkg.has_part(&part_path) {
                    pkg.remove_part(&part_path);
                    removed_override_parts.insert(part_path.clone());
                    if let Some(rels_part) = rels_path_for_word_part(&part_path)
                        && pkg.has_part(&rels_part)
                    {
                        pkg.remove_part(&rels_part);
                    }
                }
            }
        }

        // Transitively prune orphaned charts/colors/styles/diagrams/embeddings not referenced by any surviving .rels.
        loop {
            let live_targets = collect_all_referenced_targets_from_rels(pkg);
            let candidates: Vec<String> = pkg
                .part_names()
                .into_iter()
                .filter(|name| {
                    (name.starts_with("word/charts/")
                        || name.starts_with("word/diagrams/")
                        || name.starts_with("word/embeddings/"))
                        && !name.contains("/_rels/")
                        && !live_targets.contains(name)
                })
                .collect();
            if candidates.is_empty() {
                break;
            }
            for orphan_part in candidates {
                pkg.remove_part(&orphan_part);
                removed_override_parts.insert(orphan_part.clone());
                if let Some(rels_part) = rels_path_for_word_part(&orphan_part)
                    && pkg.has_part(&rels_part)
                {
                    pkg.remove_part(&rels_part);
                }
            }
        }
    }

    // Collect comment references from all surviving header/footer parts.
    for part_name in pkg.part_names() {
        if (part_name.starts_with("word/header") || part_name.starts_with("word/footer"))
            && part_name.ends_with(".xml")
            && let Ok(hf_xml) = pkg.read_part_string(&part_name)
        {
            let hf_usage = collect_slice_ref_usage(&hf_xml)?;
            usage.comment_ids.extend(hf_usage.comment_ids);
        }
    }

    // 3. Filter or strip comments and comment sidecar parts cleanly.
    if pkg
        .part_names()
        .iter()
        .any(|p| p.starts_with("word/comments") && p.ends_with(".xml"))
    {
        if usage.comment_ids.is_empty() || !pkg.has_part("word/comments.xml") {
            for part_name in pkg.part_names() {
                if part_name.starts_with("word/comments") && part_name.ends_with(".xml") {
                    pkg.remove_part(&part_name);
                    removed_override_parts.insert(part_name.clone());
                    if let Some(rels_candidate) = rels_path_for_word_part(&part_name)
                        && pkg.has_part(&rels_candidate)
                    {
                        pkg.remove_part(&rels_candidate);
                    }
                }
            }
            if pkg.has_part("word/_rels/document.xml.rels") {
                let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels")?;
                let updated_rels = strip_comment_entries_from_rels(&rels_xml)?;
                if updated_rels != rels_xml {
                    pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);
                }
            }
            if pkg.has_part("[Content_Types].xml") {
                let ct_xml = pkg.read_part_string("[Content_Types].xml")?;
                let updated_ct = strip_comment_entries_from_content_types(&ct_xml)?;
                if updated_ct != ct_xml {
                    pkg.set_part_string("[Content_Types].xml", &updated_ct);
                }
            }
        } else {
            let cm_xml = pkg.read_part_string("word/comments.xml")?;
            let (updated, kept) = filter_comments_xml(&cm_xml, &usage.comment_ids)?;
            rep.comments_kept = kept;
            if updated != cm_xml {
                pkg.set_part_string("word/comments.xml", &updated);
            }
            let kept_para_ids = collect_comment_para_ids(&updated);
            if pkg.has_part("word/commentsExtended.xml") {
                let ext_xml = pkg.read_part_string("word/commentsExtended.xml")?;
                let updated_ext = filter_comments_extended_xml(&ext_xml, &kept_para_ids)?;
                if updated_ext != ext_xml {
                    pkg.set_part_string("word/commentsExtended.xml", &updated_ext);
                }
            }
            let mut kept_durable_ids = HashSet::new();
            if pkg.has_part("word/commentsIds.xml") {
                let ids_xml = pkg.read_part_string("word/commentsIds.xml")?;
                let (updated_ids, durable) = filter_comments_ids_xml(&ids_xml, &kept_para_ids)?;
                kept_durable_ids = durable;
                if updated_ids != ids_xml {
                    pkg.set_part_string("word/commentsIds.xml", &updated_ids);
                }
            }
            if pkg.has_part("word/commentsExtensible.xml") {
                let cex_xml = pkg.read_part_string("word/commentsExtensible.xml")?;
                let updated_cex = filter_comments_extensible_xml(&cex_xml, &kept_durable_ids)?;
                if updated_cex != cex_xml {
                    pkg.set_part_string("word/commentsExtensible.xml", &updated_cex);
                }
            }
        }
    }

    // 4. Prune unused word/media/* parts & orphaned media rels across all surviving parts.
    let part_names = pkg.part_names();
    let media_parts: Vec<(String, u64)> = part_names
        .iter()
        .filter(|name| name.starts_with("word/media/"))
        .map(|name| (name.clone(), pkg.part_size(name).unwrap_or(0)))
        .collect();

    if !media_parts.is_empty() {
        let mut owned_xmls: Vec<(String, String)> = Vec::new();
        let mut owned_rels: Vec<(String, String)> = Vec::new();
        for name in &part_names {
            if name.ends_with(".rels") {
                if let Ok(s) = pkg.read_part_string(name) {
                    owned_rels.push((name.clone(), s));
                }
            } else if name.ends_with(".xml") && name != "[Content_Types].xml" {
                if let Ok(s) = pkg.read_part_string(name) {
                    owned_xmls.push((name.clone(), s));
                }
            }
        }
        let xml_refs: Vec<(&str, &str)> = owned_xmls
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let rels_refs: Vec<(&str, &str)> = owned_rels
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let audit = audit_media_references(&media_parts, &xml_refs, &rels_refs)?;
        for unused in &audit.unused_media_parts {
            pkg.remove_part(unused);
            removed_override_parts.insert(unused.clone());
        }
        rep.pruned_media_parts = audit.unused_media_parts;
        rep.pruned_media_bytes = audit.unused_media_bytes;

        let mut orphan_by_rels: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (rels_part, rel_id, _) in audit.orphaned_media_rels {
            orphan_by_rels.entry(rels_part).or_default().insert(rel_id);
        }
        for (rels_part, orphan_ids) in orphan_by_rels {
            if pkg.has_part(&rels_part) {
                let rels_xml = pkg.read_part_string(&rels_part)?;
                let (updated_rels, removed) =
                    prune_unused_media_rels_in_xml(&rels_xml, &orphan_ids)?;
                if removed > 0 {
                    pkg.set_part_string(&rels_part, &updated_rels);
                }
            }
        }
    }

    // 5. Remove dead <Override> entries from [Content_Types].xml.
    if !removed_override_parts.is_empty() && pkg.has_part("[Content_Types].xml") {
        let ct_xml = pkg.read_part_string("[Content_Types].xml")?;
        let (updated_ct, removed_ct) =
            prune_content_type_overrides_for_parts(&ct_xml, &removed_override_parts)?;
        if removed_ct > 0 {
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        }
    }

    Ok(rep)
}

fn collect_comment_para_ids(comments_xml: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let mut reader = Reader::from_str(comments_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) if e.name().as_ref() == "w:p" => {
                for a in e.attributes().flatten() {
                    if a.key.local_name().as_ref() == "paraId" {
                        let t = a.value.trim();
                        if !t.is_empty() {
                            ids.insert(t.to_ascii_uppercase());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    ids
}

fn filter_comments_extended_xml(
    ext_xml: &str,
    kept_para_ids: &HashSet<String>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(ext_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut cur_start = 0usize;
    let mut keep_cur = true;

    loop {
        let ev_s = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_e = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == "commentEx" && depth == 0 => {
                depth = 1;
                cur_start = ev_s;
                let mut para_id = None;
                let mut parent_id = None;
                for a in e.attributes().flatten() {
                    match a.key.local_name().as_ref() {
                        "paraId" => para_id = Some(a.value.trim().to_ascii_uppercase()),
                        "paraIdParent" => parent_id = Some(a.value.trim().to_ascii_uppercase()),
                        _ => {}
                    }
                }
                keep_cur = para_id.is_some_and(|p| kept_para_ids.contains(&p));
                if keep_cur && parent_id.is_some_and(|pp| !kept_para_ids.contains(&pp)) {
                    for attr in scan_tag_attributes(&ext_xml[ev_s..ev_e]) {
                        if attr.name.ends_with(":paraIdParent") || attr.name == "paraIdParent" {
                            patches.delete(ByteSpan {
                                start: ev_s + attr.ws_start,
                                end: ev_s + attr.attr_end,
                            });
                        }
                    }
                }
            }
            Event::Start(_) if depth > 0 => depth += 1,
            Event::Empty(ref e) if e.local_name().as_ref() == "commentEx" && depth == 0 => {
                let mut para_id = None;
                let mut parent_id = None;
                for a in e.attributes().flatten() {
                    match a.key.local_name().as_ref() {
                        "paraId" => para_id = Some(a.value.trim().to_ascii_uppercase()),
                        "paraIdParent" => parent_id = Some(a.value.trim().to_ascii_uppercase()),
                        _ => {}
                    }
                }
                if !para_id.is_some_and(|p| kept_para_ids.contains(&p)) {
                    patches.delete(ByteSpan {
                        start: ev_s,
                        end: ev_e,
                    });
                } else if parent_id.is_some_and(|pp| !kept_para_ids.contains(&pp)) {
                    for attr in scan_tag_attributes(&ext_xml[ev_s..ev_e]) {
                        if attr.name.ends_with(":paraIdParent") || attr.name == "paraIdParent" {
                            patches.delete(ByteSpan {
                                start: ev_s + attr.ws_start,
                                end: ev_s + attr.attr_end,
                            });
                        }
                    }
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 && !keep_cur {
                    patches.delete(ByteSpan {
                        start: cur_start,
                        end: ev_e,
                    });
                }
            }
            _ => {}
        }
    }
    if patches.is_empty() {
        Ok(ext_xml.to_string())
    } else {
        Ok(patches.apply(ext_xml)?)
    }
}

fn filter_comments_ids_xml(
    ids_xml: &str,
    kept_para_ids: &HashSet<String>,
) -> Result<(String, HashSet<String>), ReviewError> {
    let mut reader = Reader::from_str(ids_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut kept_durable = HashSet::new();
    let mut depth = 0usize;
    let mut cur_start = 0usize;
    let mut keep_cur = true;

    loop {
        let ev_s = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_e = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == "commentId" && depth == 0 => {
                depth = 1;
                cur_start = ev_s;
                let mut para_id = None;
                let mut durable_id = None;
                for a in e.attributes().flatten() {
                    match a.key.local_name().as_ref() {
                        "paraId" => para_id = Some(a.value.trim().to_ascii_uppercase()),
                        "durableId" => durable_id = Some(a.value.trim().to_ascii_uppercase()),
                        _ => {}
                    }
                }
                keep_cur = para_id.is_some_and(|p| kept_para_ids.contains(&p));
                if keep_cur && let Some(d) = durable_id {
                    kept_durable.insert(d);
                }
            }
            Event::Start(_) if depth > 0 => depth += 1,
            Event::Empty(ref e) if e.local_name().as_ref() == "commentId" && depth == 0 => {
                let mut para_id = None;
                let mut durable_id = None;
                for a in e.attributes().flatten() {
                    match a.key.local_name().as_ref() {
                        "paraId" => para_id = Some(a.value.trim().to_ascii_uppercase()),
                        "durableId" => durable_id = Some(a.value.trim().to_ascii_uppercase()),
                        _ => {}
                    }
                }
                if para_id.is_some_and(|p| kept_para_ids.contains(&p)) {
                    if let Some(d) = durable_id {
                        kept_durable.insert(d);
                    }
                } else {
                    patches.delete(ByteSpan {
                        start: ev_s,
                        end: ev_e,
                    });
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 && !keep_cur {
                    patches.delete(ByteSpan {
                        start: cur_start,
                        end: ev_e,
                    });
                }
            }
            _ => {}
        }
    }
    let updated = if patches.is_empty() {
        ids_xml.to_string()
    } else {
        patches.apply(ids_xml)?
    };
    Ok((updated, kept_durable))
}

fn filter_comments_extensible_xml(
    cex_xml: &str,
    kept_durable_ids: &HashSet<String>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(cex_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut cur_start = 0usize;
    let mut keep_cur = true;

    loop {
        let ev_s = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_e = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == "commentExtensible" && depth == 0 => {
                depth = 1;
                cur_start = ev_s;
                let mut durable_id = None;
                for a in e.attributes().flatten() {
                    if a.key.local_name().as_ref() == "durableId" {
                        durable_id = Some(a.value.trim().to_ascii_uppercase());
                    }
                }
                keep_cur = durable_id.is_some_and(|d| kept_durable_ids.contains(&d));
            }
            Event::Start(_) if depth > 0 => depth += 1,
            Event::Empty(ref e) if e.local_name().as_ref() == "commentExtensible" && depth == 0 => {
                let mut durable_id = None;
                for a in e.attributes().flatten() {
                    if a.key.local_name().as_ref() == "durableId" {
                        durable_id = Some(a.value.trim().to_ascii_uppercase());
                    }
                }
                if !durable_id.is_some_and(|d| kept_durable_ids.contains(&d)) {
                    patches.delete(ByteSpan {
                        start: ev_s,
                        end: ev_e,
                    });
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 && !keep_cur {
                    patches.delete(ByteSpan {
                        start: cur_start,
                        end: ev_e,
                    });
                }
            }
            _ => {}
        }
    }
    if patches.is_empty() {
        Ok(cex_xml.to_string())
    } else {
        Ok(patches.apply(cex_xml)?)
    }
}

fn filter_notes_xml(
    notes_xml: &str,
    note_tag: &str,
    referenced_ids: &BTreeSet<String>,
) -> Result<(String, usize), ReviewError> {
    let mut reader = Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut kept_user_notes = 0usize;

    let mut depth = 0usize;
    let mut cur_start = 0usize;
    let mut keep_cur = true;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == note_tag && depth == 0 => {
                depth = 1;
                cur_start = ev_start;
                let (is_reserved, is_referenced) = classify_note_attrs(e, referenced_ids);
                keep_cur = is_reserved || is_referenced;
                if !is_reserved && keep_cur {
                    kept_user_notes += 1;
                }
            }
            Event::Start(_) if depth > 0 => {
                depth += 1;
            }
            Event::Empty(ref e) if e.name().as_ref() == note_tag && depth == 0 => {
                let (is_reserved, is_referenced) = classify_note_attrs(e, referenced_ids);
                if !is_reserved && !is_referenced {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if !is_reserved {
                    kept_user_notes += 1;
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 && !keep_cur {
                    patches.delete(ByteSpan {
                        start: cur_start,
                        end: ev_end,
                    });
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((notes_xml.to_string(), kept_user_notes));
    }
    let updated = patches.apply(notes_xml)?;
    verify_well_formed_xml(&updated)?;
    Ok((updated, kept_user_notes))
}

fn classify_note_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    referenced_ids: &BTreeSet<String>,
) -> (bool, bool) {
    let mut id_str: Option<String> = None;
    let mut is_separator = false;
    for a in e.attributes().flatten() {
        match a.key.as_ref() {
            "w:id" => id_str = Some(a.value.trim().to_string()),
            "w:type" => {
                is_separator = matches!(
                    a.value.trim(),
                    "separator" | "continuationSeparator" | "continuationNotice"
                );
            }
            _ => {}
        }
    }
    let id_is_reserved = id_str
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|n| n <= 0);
    let is_reserved = is_separator || id_is_reserved;
    let is_referenced = id_str
        .as_deref()
        .is_some_and(|id| referenced_ids.contains(id));
    (is_reserved, is_referenced)
}

fn filter_comments_xml(
    comments_xml: &str,
    referenced_ids: &BTreeSet<String>,
) -> Result<(String, usize), ReviewError> {
    let mut reader = Reader::from_str(comments_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut kept = 0usize;

    let mut depth = 0usize;
    let mut cur_start = 0usize;
    let mut keep_cur = true;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == "w:comment" && depth == 0 => {
                depth = 1;
                cur_start = ev_start;
                let id = read_attr_str(e, "w:id");
                keep_cur = id.as_deref().is_some_and(|i| referenced_ids.contains(i));
                if keep_cur {
                    kept += 1;
                }
            }
            Event::Start(_) if depth > 0 => depth += 1,
            Event::Empty(ref e) if e.name().as_ref() == "w:comment" && depth == 0 => {
                let id = read_attr_str(e, "w:id");
                if id.as_deref().is_some_and(|i| referenced_ids.contains(i)) {
                    kept += 1;
                } else {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 && !keep_cur {
                    patches.delete(ByteSpan {
                        start: cur_start,
                        end: ev_end,
                    });
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((comments_xml.to_string(), kept));
    }
    let updated = patches.apply(comments_xml)?;
    verify_well_formed_xml(&updated)?;
    Ok((updated, kept))
}

fn sanitize_prefix(raw: &str) -> String {
    let s = sanitize_slug(raw);
    if s.is_empty() { "part".to_string() } else { s }
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_underscore = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '-' {
            out.push(ch);
            last_underscore = false;
        } else if !last_underscore {
            out.push('_');
            last_underscore = true;
        }
        if out.chars().count() >= 40 {
            break;
        }
    }
    while out.ends_with('_') || out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bookmarks::validate_bookmarks;

    #[derive(Clone, Default)]
    struct MemPkg {
        parts: BTreeMap<String, Vec<u8>>,
    }

    impl MemPkg {
        fn set_str(&mut self, name: &str, s: &str) {
            self.parts.insert(name.to_string(), s.as_bytes().to_vec());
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
                .ok_or_else(|| ReviewError::Edit(format!("missing part '{name}'")))?;
            String::from_utf8(bytes.clone()).map_err(|e| ReviewError::Edit(e.to_string()))
        }

        fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
            self.parts
                .get(name)
                .cloned()
                .ok_or_else(|| ReviewError::Edit(format!("missing part '{name}'")))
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

    impl SplitPackageWrite for MemPkg {
        fn remove_part(&mut self, name: &str) {
            self.parts.remove(name);
        }

        fn part_size(&self, name: &str) -> Option<u64> {
            self.parts.get(name).map(|v| v.len() as u64)
        }
    }

    fn seed_rich_pkg() -> MemPkg {
        let mut pkg = MemPkg::default();
        pkg.set_str(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/><Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/><Override PartName="/word/header2.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/></Types>"#,
        );
        pkg.set_str(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_str(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/ch1.png"/><Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/ch2.png"/><Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/><Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header2.xml"/></Relationships>"#,
        );
        pkg.set_str(
            "word/styles.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="H2Custom"><w:name w:val="Custom H2"/><w:basedOn w:val="Heading2"/></w:style><w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style></w:styles>"#,
        );
        pkg.set_str(
            "word/footnotes.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote><w:footnote w:id="1"><w:p><w:r><w:t>Note One</w:t></w:r></w:p></w:footnote><w:footnote w:id="2"><w:p><w:r><w:t>Note Two</w:t></w:r></w:p></w:footnote></w:footnotes>"#,
        );
        pkg.set_str(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Header 1</w:t></w:r></w:p></w:hdr>"#,
        );
        pkg.set_str(
            "word/header2.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:p><w:r><w:drawing><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rIdH2"/></w:drawing></w:r></w:p></w:hdr>"#,
        );
        pkg.set_str(
            "word/_rels/header2.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdH2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/hdr2.png"/></Relationships>"#,
        );
        pkg.set_str(
            "docProps/custom.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>keep-zotero</vt:lpwstr></property></Properties>"#,
        );
        pkg.set_part_bytes("word/media/ch1.png", vec![1u8; 100]);
        pkg.set_part_bytes("word/media/ch2.png", vec![2u8; 200]);
        pkg.set_part_bytes("word/media/hdr2.png", vec![3u8; 300]);
        pkg.set_str(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                r#"<w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="1"/></w:pPr><w:bookmarkStart w:id="99" w:name="_GoBack"/><w:r><w:t>Chapter One</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Body 1</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r><w:r><w:drawing><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rId3"/></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="default" r:id="rId5"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="1"/></w:pPr><w:r><w:t>Chapter Two</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="H2Custom"/></w:pPr><w:r><w:t>Sub 2.1</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Body 2</w:t></w:r><w:bookmarkEnd w:id="99"/><w:r><w:footnoteReference w:id="2"/></w:r><w:r><w:drawing><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rId4"/></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr><w:headerReference w:type="default" r:id="rId6"/><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg
    }

    #[test]
    fn split_by_heading1_prunes_media_footnotes_headers_and_cross_bookmarks() {
        let src = seed_rich_pkg();
        let (rep, outs) = split_package(
            &src,
            &SplitOptions {
                by: Some(SplitByKind::Heading1),
                ranges: None,
                prefix: "manuscript".to_string(),
            },
            || Ok(src.clone()),
        )
        .unwrap();

        assert_eq!(rep.chunks_created, 2);
        assert_eq!(outs[0].info.label, "Chapter One");
        assert_eq!(outs[0].info.file_name, "manuscript_01_Chapter_One.docx");
        assert_eq!(outs[0].info.footnotes_kept, 1);
        assert_eq!(outs[0].info.headers_footers_pruned, 1);
        assert!(outs[0].package.has_part("word/media/ch1.png"));
        assert!(!outs[0].package.has_part("word/media/ch2.png"));
        assert!(!outs[0].package.has_part("word/media/hdr2.png"));
        assert!(!outs[0].package.has_part("word/header2.xml"));
        assert!(outs[0].package.has_part("word/header1.xml"));
        assert!(outs[0].package.has_part("docProps/custom.xml"));

        let d0 = outs[0]
            .package
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(d0.contains(r#"mc:Ignorable="w14""#));
        assert!(d0.contains(r#"w:w="11906""#));
        assert!(validate_bookmarks(&d0).is_empty());
        let fn0 = outs[0]
            .package
            .read_part_string("word/footnotes.xml")
            .unwrap();
        assert!(fn0.contains("Note One"));
        assert!(!fn0.contains("Note Two"));
        assert!(fn0.contains(r#"w:type="separator""#));

        assert_eq!(outs[1].info.label, "Chapter Two");
        assert!(!outs[1].package.has_part("word/media/ch1.png"));
        assert!(outs[1].package.has_part("word/media/ch2.png"));
        assert!(outs[1].package.has_part("word/media/hdr2.png"));
        assert!(!outs[1].package.has_part("word/header1.xml"));
        assert!(outs[1].package.has_part("word/header2.xml"));
        let d1 = outs[1]
            .package
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(validate_bookmarks(&d1).is_empty());
        let fn1 = outs[1]
            .package
            .read_part_string("word/footnotes.xml")
            .unwrap();
        assert!(!fn1.contains("Note One"));
        assert!(fn1.contains("Note Two"));
    }

    #[test]
    fn split_by_heading2_section_and_ranges_cover_all_modes() {
        let src = seed_rich_pkg();
        let (h2_rep, _) = split_package(
            &src,
            &SplitOptions {
                by: Some(SplitByKind::Heading2),
                ranges: None,
                prefix: "ms".to_string(),
            },
            || Ok(src.clone()),
        )
        .unwrap();
        assert_eq!(h2_rep.chunks_created, 3);
        assert_eq!(h2_rep.slices[2].label, "Sub 2.1");

        let (sec_rep, sec_outs) = split_package(
            &src,
            &SplitOptions {
                by: Some(SplitByKind::Section),
                ranges: None,
                prefix: "sec".to_string(),
            },
            || Ok(src.clone()),
        )
        .unwrap();
        assert_eq!(sec_rep.chunks_created, 2);
        let s0_doc = sec_outs[0]
            .package
            .read_part_string("word/document.xml")
            .unwrap();
        // Promoted trailing <w:sectPr> appears once at the end, stripped from inter-paragraph pPr.
        assert_eq!(s0_doc.matches("<w:sectPr").count(), 1);
        assert!(s0_doc.contains(r#"r:id="rId5""#));

        let (rng_rep, rng_outs) = split_package(
            &src,
            &SplitOptions {
                by: None,
                ranges: Some("p0..p1,p3..p5".to_string()),
                prefix: "rng".to_string(),
            },
            || Ok(src.clone()),
        )
        .unwrap();
        assert_eq!(rng_rep.chunks_created, 2);
        assert_eq!(rng_outs[0].info.para_count, 2);
        assert_eq!(rng_outs[1].info.para_count, 3);
    }

    #[test]
    fn strip_dangling_cross_boundary_markers_removes_full_paired_tags() {
        let mut src = seed_rich_pkg();
        src.set_str(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="1"/></w:pPr>"#,
                r#"<w:bookmarkStart w:id="99" w:name="_GoBack"></w:bookmarkStart>"#,
                r#"<w:commentRangeStart w:id="10"></w:commentRangeStart>"#,
                r#"<w:bookmarkStart w:id="1" w:name="local"></w:bookmarkStart>"#,
                r#"<w:r><w:t>Chapter One</w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="1"></w:bookmarkEnd>"#,
                r#"</w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="1"/></w:pPr>"#,
                r#"<w:r><w:t>Chapter Two</w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="99"></w:bookmarkEnd>"#,
                r#"<w:commentRangeEnd w:id="10"></w:commentRangeEnd>"#,
                r#"</w:p>"#,
                r#"<w:sectPr/>"#,
                r#"</w:body></w:document>"#,
            ),
        );

        let (rep, outs) = split_package(
            &src,
            &SplitOptions {
                by: Some(SplitByKind::Heading1),
                ranges: None,
                prefix: "paired".to_string(),
            },
            || Ok(src.clone()),
        )
        .unwrap();
        assert_eq!(rep.chunks_created, 2);

        let d0 = outs[0]
            .package
            .read_part_string("word/document.xml")
            .unwrap();
        verify_well_formed_xml(&d0).unwrap();
        assert!(!d0.contains(r#"w:id="99""#));
        assert!(!d0.contains("</w:bookmarkStart>") || d0.contains(r#"w:id="1""#));
        assert!(!d0.contains("w:commentRangeStart"));
        assert!(!d0.contains("</w:commentRangeStart>"));
        assert!(d0.contains(r#"<w:bookmarkStart w:id="1" w:name="local"></w:bookmarkStart>"#));
        assert!(d0.contains(r#"<w:bookmarkEnd w:id="1"></w:bookmarkEnd>"#));

        let d1 = outs[1]
            .package
            .read_part_string("word/document.xml")
            .unwrap();
        verify_well_formed_xml(&d1).unwrap();
        assert!(!d1.contains("w:bookmarkEnd"));
        assert!(!d1.contains("</w:bookmarkEnd>"));
        assert!(!d1.contains("w:commentRangeEnd"));
        assert!(!d1.contains("</w:commentRangeEnd>"));
    }
}
