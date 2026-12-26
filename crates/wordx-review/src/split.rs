use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, verify_well_formed_xml};

use crate::ReviewError;
use crate::accept::{strip_comment_entries_from_content_types, strip_comment_entries_from_rels};
use crate::layout::{SectPrSlot, find_body_bounds, find_body_section_slots};
use crate::merge::{MergePackageRead, MergePackageWrite};
use crate::sanitize::{
    audit_media_references, prune_content_type_overrides_for_parts, prune_unused_media_rels_in_xml,
    resolve_rel_target,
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
            &doc_index,
            &children,
            &sect_slots,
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
    let mut in_ppr = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:pPr" => in_ppr = true,
                "w:outlineLvl" if in_ppr => {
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
            Ok(Event::Empty(ref e)) if in_ppr && e.name().as_ref() == "w:outlineLvl" => {
                for a in e.attributes().flatten() {
                    if a.key.as_ref() == "w:val" {
                        if let Ok(v) = a.value.trim().parse::<u8>() {
                            return Some(if v <= 8 { Some(v + 1) } else { None });
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == "w:pPr" => break,
            _ => {}
        }
    }
    None
}

fn build_heading_level_map(styles_xml: Option<&str>) -> Result<HashMap<String, u8>, ReviewError> {
    let mut resolved_map = HashMap::new();
    let Some(sxml) = styles_xml else {
        return Ok(resolved_map);
    };

    // Include explicit alias resolution for Heading 1 & Heading 2.
    if let Some(h1) = resolve_style_id(sxml, "Heading 1") {
        resolved_map.insert(h1, 1);
    }
    if let Some(h2) = resolve_style_id(sxml, "Heading 2") {
        resolved_map.insert(h2, 2);
    }

    let mut reader = Reader::from_str(sxml);
    reader.config_mut().trim_text(false);
    let mut metas: Vec<StyleHeadingMeta> = Vec::new();

    let mut cur_id: Option<String> = None;
    let mut cur_name: Option<String> = None;
    let mut cur_outline: Option<Option<u8>> = None;
    let mut cur_based_on: Option<String> = None;
    let mut in_ppr = false;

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
                        in_ppr = false;
                    } else {
                        cur_id = None;
                    }
                }
                "w:pPr" if cur_id.is_some() => in_ppr = true,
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
                "w:outlineLvl" if cur_id.is_some() && in_ppr => {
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
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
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
                "w:outlineLvl" if cur_id.is_some() && in_ppr => {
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
                "w:pPr" => in_ppr = false,
                "w:style" => {
                    in_ppr = false;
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
        if let Some(lvl) =
            resolve_style_heading_chain(meta.style_id.as_str(), &by_id, &resolved_map)
        {
            resolved_map.insert(meta.style_id.clone(), lvl);
        }
    }

    Ok(resolved_map)
}

fn resolve_style_heading_chain(
    start_id: &str,
    by_id: &HashMap<&str, &StyleHeadingMeta>,
    seed_map: &HashMap<String, u8>,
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
                .or_else(|| infer_explicit_heading_level(cur));
        };
        if let Some(outline) = meta.outline_lvl {
            return outline;
        }
        if let Some(lvl) = meta
            .name
            .as_deref()
            .and_then(infer_explicit_heading_level)
            .or_else(|| infer_explicit_heading_level(&meta.style_id))
            .or_else(|| seed_map.get(&meta.style_id).copied())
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
    style_headings: &HashMap<String, u8>,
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
    style_headings
        .get(style_id)
        .copied()
        .or_else(|| infer_explicit_heading_level(style_id))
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
    style_headings: &HashMap<String, u8>,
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
    for spec in specs {
        let mut first_child: Option<usize> = None;
        let mut last_child: Option<usize> = None;
        for (c_idx, child) in children.iter().enumerate() {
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
                "paragraph range p{}..p{} did not match any body elements",
                spec.start, spec.end
            )));
        };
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

#[allow(clippy::too_many_arguments)]
fn build_slice_document_xml(
    source_doc_xml: &str,
    body_open_end: usize,
    body_close_start: usize,
    doc_index: &DocumentIndex,
    children: &[BodyChild],
    sect_slots: &[SectPrSlot],
    start_child: usize,
    end_child: usize,
) -> Result<String, ReviewError> {
    let end_span = children[end_child].span;
    let tail_anchor_byte = children[end_child]
        .para_range
        .and_then(|(_, last_p)| doc_index.paragraphs.get(last_p))
        .map(|p| p.span.start)
        .unwrap_or(end_span.start);

    // Find the section properties slot that governs the final element of this slice.
    let active_slot = sect_slots
        .iter()
        .find(|s| s.span.start >= tail_anchor_byte)
        .or_else(|| sect_slots.last());

    let mut body_buf = String::new();
    for idx in start_child..=end_child {
        let span = children[idx].span;
        if idx == end_child
            && let Some(slot) = active_slot
            && !slot.is_body_trailing
            && slot.span.start >= span.start
            && slot.span.end <= span.end
        {
            // Strip inline <w:sectPr> from the last child's <w:pPr>; we promote it below.
            let rel_s = slot.span.start - span.start;
            let rel_e = slot.span.end - span.start;
            let raw = &source_doc_xml[span.start..span.end];
            body_buf.push_str(&raw[..rel_s]);
            body_buf.push_str(&raw[rel_e..]);
        } else {
            body_buf.push_str(&source_doc_xml[span.start..span.end]);
        }
    }

    if let Some(slot) = active_slot {
        body_buf.push_str(slot.span.slice(source_doc_xml));
    }

    let mut assembled = String::with_capacity(
        body_open_end + body_buf.len() + (source_doc_xml.len() - body_close_start),
    );
    assembled.push_str(&source_doc_xml[..body_open_end]);
    assembled.push_str(&body_buf);
    assembled.push_str(&source_doc_xml[body_close_start..]);

    let cleaned = strip_dangling_cross_boundary_markers(&assembled)?;
    verify_well_formed_xml(&cleaned)?;
    Ok(cleaned)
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
/// `<w:commentRangeStart>` / `<w:commentRangeEnd>` tags caused by slicing across paragraphs.
fn strip_dangling_cross_boundary_markers(doc_xml: &str) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut bm_starts: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut bm_ends: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut cm_starts: HashMap<String, Vec<ByteSpan>> = HashMap::new();
    let mut cm_ends: HashMap<String, Vec<ByteSpan>> = HashMap::new();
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
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                depth += 1;
                if let Some((kind, id)) = extract_marker_kind_and_id(e) {
                    open_markers.push((kind, id, ev_start, depth));
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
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
                if qn.as_ref() == "mc:Fallback" {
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
                    .rposition(|(k, _, _, d)| *d == closing_depth && k.tag_name() == qn.as_ref())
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
    if patches.is_empty() {
        return Ok(doc_xml.to_string());
    }
    let updated = patches.apply(doc_xml)?;
    Ok(updated)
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

fn prune_slice_package<W: SplitPackageWrite>(
    pkg: &mut W,
    slice_doc_xml: &str,
) -> Result<PruneReport, ReviewError> {
    let usage = collect_slice_ref_usage(slice_doc_xml)?;
    let mut rep = PruneReport::default();
    let mut removed_override_parts: BTreeSet<String> = BTreeSet::new();

    // 1. Filter footnotes & endnotes to keep only reserved separators + notes referenced in this slice.
    if pkg.has_part("word/footnotes.xml") {
        let fn_xml = pkg.read_part_string("word/footnotes.xml")?;
        let (updated, kept) = filter_notes_xml(&fn_xml, "w:footnote", &usage.footnote_ids)?;
        rep.footnotes_kept = kept;
        if updated != fn_xml {
            pkg.set_part_string("word/footnotes.xml", &updated);
        }
    }
    if pkg.has_part("word/endnotes.xml") {
        let en_xml = pkg.read_part_string("word/endnotes.xml")?;
        let (updated, kept) = filter_notes_xml(&en_xml, "w:endnote", &usage.endnote_ids)?;
        rep.endnotes_kept = kept;
        if updated != en_xml {
            pkg.set_part_string("word/endnotes.xml", &updated);
        }
    }

    // 2. Filter or strip comments cleanly.
    if pkg.has_part("word/comments.xml") {
        if usage.comment_ids.is_empty() {
            for part_name in pkg.part_names() {
                if part_name.starts_with("word/comments") && part_name.ends_with(".xml") {
                    pkg.remove_part(&part_name);
                    removed_override_parts.insert(part_name.clone());
                    let rels_candidate = format!(
                        "word/_rels/{}.rels",
                        part_name.strip_prefix("word/").unwrap_or(&part_name)
                    );
                    if pkg.has_part(&rels_candidate) {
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
        }
    }

    // 3. Prune unused header/footer parts & their document.xml.rels entries (must run before media audit
    // so media used exclusively in an unused chapter's header/footer is also pruned).
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels")?;
        let mut dead_hf_rids = BTreeSet::new();
        let mut dead_hf_targets = BTreeSet::new();
        let mut live_hf_targets = BTreeSet::new();

        let mut reader = Reader::from_str(&rels_xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e)
                    if e.local_name().as_ref() == "Relationship" =>
                {
                    let mut id = None;
                    let mut rel_type = None;
                    let mut target = None;
                    let mut external = false;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            "Id" => id = Some(a.value.to_string()),
                            "Type" => rel_type = Some(a.value.to_string()),
                            "Target" => target = Some(a.value.to_string()),
                            "TargetMode" => {
                                external = a.value.trim().eq_ignore_ascii_case("External");
                            }
                            _ => {}
                        }
                    }
                    if external {
                        continue;
                    }
                    if let (Some(id), Some(rt), Some(t)) = (id, rel_type, target) {
                        let rt_low = rt.to_ascii_lowercase();
                        if rt_low.ends_with("/header") || rt_low.ends_with("/footer") {
                            let resolved = resolve_rel_target("word/document.xml", &t);
                            if usage.hdr_ftr_rids.contains(id.trim()) {
                                live_hf_targets.insert(resolved);
                            } else {
                                dead_hf_rids.insert(id.trim().to_string());
                                dead_hf_targets.insert(resolved);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if !dead_hf_rids.is_empty() {
            let (updated_rels, _) = prune_unused_media_rels_in_xml(&rels_xml, &dead_hf_rids)?;
            pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);

            for part_path in dead_hf_targets {
                if !live_hf_targets.contains(&part_path) && pkg.has_part(&part_path) {
                    pkg.remove_part(&part_path);
                    removed_override_parts.insert(part_path.clone());
                    rep.headers_footers_pruned += 1;
                    if let Some(base) = part_path.strip_prefix("word/") {
                        let rels_part = format!("word/_rels/{base}.rels");
                        if pkg.has_part(&rels_part) {
                            pkg.remove_part(&rels_part);
                        }
                    }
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
