use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use wordx_cite::detect_citations;
use wordx_span::{
    BarrierKind, ByteSpan, DocumentIndex, EditableCluster, EditableRun, InsWrapperInfo,
    ParagraphSpan, PatchSet, ProtectedBarrier, RunBuilder, RunStyle,
    extract_editable_clusters_with_context, extract_para_style_template,
    extract_protected_barriers_with_context, inject_ppr_revision_marker,
};

use crate::diff::{DiffSpan, diff_token_slices, token_offsets, tokenize_for_diff};
use crate::rich::{
    InlinePiece, RichMode, compile_inline_xml, compile_omml_piece, parse_inline_markup,
};
use crate::track::{build_run_with_rpr_xml as build_run_with_rpr, emit_cluster_slice};
use crate::{ReviewError, TrackChangeBuilder};

/// Selects a target paragraph by index (`p12` or `12`), stable `w14:paraId` (`id:HEX`),
/// Word bookmark name (`bm:NAME`), or unique anchor substring.
#[derive(Debug, Clone)]
pub enum ParaSelector {
    Index(usize),
    ParaId(String),
    Bookmark(String),
    Anchor(String),
}

impl ParaSelector {
    pub fn from_args(para: Option<&str>, anchor: Option<&str>) -> Result<Self, ReviewError> {
        match (para, anchor) {
            (Some(p), None) => {
                let t = p.trim();
                if let Some(id_hex) = t.strip_prefix("id:") {
                    let clean = id_hex.trim();
                    if clean.is_empty() {
                        return Err(ReviewError::Edit("empty w14:paraId after 'id:'".into()));
                    }
                    return Ok(Self::ParaId(clean.to_string()));
                }
                if let Some(bm_name) = t.strip_prefix("bm:") {
                    let clean = bm_name.trim();
                    if clean.is_empty() {
                        return Err(ReviewError::Edit("empty bookmark name after 'bm:'".into()));
                    }
                    return Ok(Self::Bookmark(clean.to_string()));
                }
                let idx = t.trim_start_matches('p').parse::<usize>().map_err(|_| {
                    ReviewError::Edit(format!(
                        "invalid paragraph selector '{p}' (expected pN, id:HEX, or bm:NAME)"
                    ))
                })?;
                Ok(Self::Index(idx))
            }
            (None, Some(a)) => {
                if a.trim().is_empty() {
                    return Err(ReviewError::Edit("anchor text cannot be empty".to_string()));
                }
                Ok(Self::Anchor(a.to_string()))
            }
            (Some(_), Some(_)) => Err(ReviewError::Edit(
                "specify either --para or --anchor, not both".to_string(),
            )),
            (None, None) => Err(ReviewError::Edit(
                "must specify either --para <pN> or --anchor <text>".to_string(),
            )),
        }
    }

    /// Parses either an explicit selector (`pN`, `N`, `id:HEX`, `bm:NAME`) or anchor text.
    pub fn from_flexible(raw: &str) -> Result<Self, ReviewError> {
        let t = raw.trim();
        let is_para = t.starts_with("id:")
            || t.starts_with("bm:")
            || (t.starts_with('p') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()))
            || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()));
        if is_para {
            Self::from_args(Some(t), None)
        } else {
            Self::from_args(None, Some(t))
        }
    }
}

/// Options governing surgical edits.
#[derive(Debug, Clone)]
pub struct EditOptions {
    pub track_changes: bool,
    pub author: String,
    pub date_iso: Option<String>,
    pub mode: RichMode,
    pub allow_citation_delete: bool,
    pub word_diff: bool,
    pub preserve_heading_props: bool,
}

impl Default for EditOptions {
    fn default() -> Self {
        Self {
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        }
    }
}

impl EditOptions {
    pub fn resolved_date(&self) -> String {
        self.date_iso
            .clone()
            .unwrap_or_else(crate::time_util::utc_now_iso8601)
    }
}

/// Summary returned after an edit operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditReport {
    pub action: String,
    pub para_idx: usize,
    pub replacements: usize,
    pub track_changes: bool,
}

/// Options for [`edit_replace_text_detailed`], extending [`EditOptions`] with
/// replacement-specific controls such as inline `<w:vertAlign>` preservation.
#[derive(Debug, Clone, Default)]
pub struct ReplaceTextOptions {
    pub base: EditOptions,
    pub include_sdt: bool,
    pub preserve_vert_align: bool,
}

/// Metadata describing an inline `<w:vertAlign>` run inside a matched `--old` span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VertAlignRunInfo {
    pub vert_align: String,
    pub text: String,
}

/// Structured diagnostic warning emitted when `replace-text` reduces the count of
/// inline `<w:vertAlign w:val="superscript|subscript"/>` runs in a matched span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VertAlignWarning {
    pub code: String,
    pub para_idx: usize,
    pub old_vert_align_runs: usize,
    pub new_vert_align_runs: usize,
    pub plain_mode: bool,
    pub affected_runs: Vec<VertAlignRunInfo>,
    pub message: String,
}

/// Detailed report returned by [`edit_replace_text_detailed`], extending [`EditReport`]
/// with structured `<w:vertAlign>` diagnostic warnings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceTextReport {
    #[serde(flatten)]
    pub base: EditReport,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<VertAlignWarning>,
}

/// Resolves a paragraph selector against `DocumentIndex`.
pub fn resolve_paragraph<'a>(
    index: &'a DocumentIndex,
    selector: &ParaSelector,
) -> Result<&'a ParagraphSpan, ReviewError> {
    match selector {
        ParaSelector::Index(i) => index.paragraphs.get(*i).ok_or_else(|| {
            ReviewError::Edit(format!(
                "paragraph index p{i} out of range (0..{})",
                index.paragraphs.len()
            ))
        }),
        ParaSelector::ParaId(hex) => index
            .paragraphs
            .iter()
            .find(|p| {
                p.para_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(hex))
            })
            .ok_or_else(|| {
                ReviewError::Edit(format!("no paragraph found with w14:paraId '{hex}'"))
            }),
        ParaSelector::Bookmark(name) => {
            let bm = index
                .bookmarks
                .iter()
                .find(|b| b.name == *name)
                .ok_or_else(|| ReviewError::Edit(format!("bookmark '{name}' not found")))?;
            let pidx = bm.para_idx.ok_or_else(|| {
                ReviewError::Edit(format!("bookmark '{name}' is not inside a paragraph"))
            })?;
            index.paragraphs.get(pidx).ok_or_else(|| {
                ReviewError::Edit(format!("bookmark '{name}' paragraph index out of range"))
            })
        }
        ParaSelector::Anchor(needle) => {
            let matches: Vec<&ParagraphSpan> = index
                .paragraphs
                .iter()
                .filter(|p| p.final_text.contains(needle.as_str()))
                .collect();
            match matches.len() {
                0 => Err(ReviewError::Edit(format!(
                    "anchor '{needle}' matched 0 paragraphs"
                ))),
                1 => Ok(matches[0]),
                n => {
                    let ids: Vec<String> = matches
                        .iter()
                        .take(6)
                        .map(|p| format!("p{}", p.index))
                        .collect();
                    Err(ReviewError::Edit(format!(
                        "anchor '{needle}' matched {n} paragraphs ({}); narrow the anchor or use --para",
                        ids.join(", ")
                    )))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RprStyleFlags {
    bold: bool,
    italic: bool,
    sup: bool,
    sub: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RprLocalProps {
    bold: bool,
    bold_cs: bool,
    italic: bool,
    italic_cs: bool,
    underline: Option<String>,
    strike: bool,
    dstrike: bool,
    vert_align: Option<String>,
}

impl RprLocalProps {
    fn style_flags(&self) -> RprStyleFlags {
        RprStyleFlags {
            bold: self.bold,
            italic: self.italic,
            sup: self.vert_align.as_deref() == Some("superscript"),
            sub: self.vert_align.as_deref() == Some("subscript"),
        }
    }

    fn has_any_local_formatting(&self) -> bool {
        self.bold
            || self.bold_cs
            || self.italic
            || self.italic_cs
            || self.underline.is_some()
            || self.strike
            || self.dstrike
            || self.vert_align.is_some()
    }
}

fn is_rpr_local_toggle_or_vert_align(name: &str) -> bool {
    matches!(
        name,
        "w:vertAlign" | "w:b" | "w:bCs" | "w:i" | "w:iCs" | "w:u" | "w:strike" | "w:dstrike"
    )
}

fn parse_rpr_local_props(rpr_xml: Option<&str>) -> RprLocalProps {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut props = RprLocalProps::default();
    let Some(xml) = rpr_xml else {
        return props;
    };
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth: usize = 0;
    let mut saw_root_rpr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                if depth == 0 {
                    if e.name().as_ref() == "w:rPr" {
                        saw_root_rpr = true;
                    }
                    depth = 1;
                    continue;
                }
                if saw_root_rpr && depth == 1 {
                    apply_rpr_element_to_props(e, &mut props);
                }
                depth += 1;
            }
            Ok(Event::Empty(ref e)) => {
                if depth == 0 {
                    break;
                }
                if saw_root_rpr && depth == 1 {
                    apply_rpr_element_to_props(e, &mut props);
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(_) => {}
        }
    }
    props
}

fn apply_rpr_element_to_props(e: &quick_xml::events::BytesStart<'_>, props: &mut RprLocalProps) {
    match e.name().as_ref() {
        "w:b" => props.bold = wordx_span::parse_on_off_raw(e),
        "w:bCs" => props.bold_cs = wordx_span::parse_on_off_raw(e),
        "w:i" => props.italic = wordx_span::parse_on_off_raw(e),
        "w:iCs" => props.italic_cs = wordx_span::parse_on_off_raw(e),
        "w:strike" => props.strike = wordx_span::parse_on_off_raw(e),
        "w:dstrike" => props.dstrike = wordx_span::parse_on_off_raw(e),
        "w:u" => {
            let mut val: Option<String> = Some(String::new());
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val" {
                    let v = wordx_span::decode_attr_value(&a)
                        .map(|s| s.into_owned())
                        .unwrap_or_else(|_| a.value.to_string());
                    if v.eq_ignore_ascii_case("none") || v.is_empty() {
                        val = None;
                    } else {
                        val = Some(v);
                    }
                }
            }
            props.underline = val;
        }
        "w:vertAlign" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val" {
                    let v = wordx_span::decode_attr_value(&a)
                        .map(|s| s.into_owned())
                        .unwrap_or_else(|_| a.value.to_string());
                    if v.eq_ignore_ascii_case("superscript") {
                        props.vert_align = Some("superscript".to_string());
                    } else if v.eq_ignore_ascii_case("subscript") {
                        props.vert_align = Some("subscript".to_string());
                    } else {
                        props.vert_align = None;
                    }
                }
            }
        }
        _ => {}
    }
}

fn rpr_contains_any_local_tag(rpr_xml: Option<&str>) -> bool {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let Some(xml) = rpr_xml else {
        return false;
    };
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth: usize = 0;
    let mut saw_root_rpr = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return false,
            Ok(Event::Start(ref e)) => {
                if depth == 0 {
                    if e.name().as_ref() == "w:rPr" {
                        saw_root_rpr = true;
                    }
                    depth = 1;
                    continue;
                }
                if saw_root_rpr
                    && depth == 1
                    && is_rpr_local_toggle_or_vert_align(e.name().as_ref())
                {
                    return true;
                }
                depth += 1;
            }
            Ok(Event::Empty(ref e)) => {
                if depth == 0 {
                    return false;
                }
                if saw_root_rpr
                    && depth == 1
                    && is_rpr_local_toggle_or_vert_align(e.name().as_ref())
                {
                    return true;
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(_) => {}
        }
    }
}

pub(crate) fn strip_xml_children_by(
    xml: &str,
    root_tag: &str,
    should_strip: fn(&quick_xml::events::BytesStart<'_>) -> bool,
    fallback_on_patch_err: bool,
) -> Option<String> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    if xml.trim().is_empty() {
        return None;
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut elem_depth: usize = 0;
    let mut strip_depth: usize = 0;
    let mut strip_start: usize = 0;
    let mut has_remaining_child = false;
    let mut saw_root = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(_) => return Some(xml.to_string()),
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                if elem_depth == 0 {
                    if e.name().as_ref() == root_tag {
                        saw_root = true;
                    }
                    elem_depth = 1;
                    continue;
                }
                if strip_depth > 0 {
                    strip_depth += 1;
                } else if saw_root && elem_depth == 1 && should_strip(e) {
                    strip_start = ev_start;
                    strip_depth = 1;
                } else if elem_depth == 1 {
                    has_remaining_child = true;
                }
                elem_depth += 1;
            }
            Event::Empty(ref e) => {
                if elem_depth == 0 {
                    if e.name().as_ref() == root_tag {
                        return None;
                    }
                    return Some(xml.to_string());
                }
                if strip_depth > 0 {
                    continue;
                }
                if saw_root && elem_depth == 1 && should_strip(e) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if elem_depth == 1 {
                    has_remaining_child = true;
                }
            }
            Event::End(_) => {
                if elem_depth == 0 {
                    continue;
                }
                elem_depth -= 1;
                if strip_depth > 0 {
                    strip_depth -= 1;
                    if strip_depth == 0 {
                        patches.delete(ByteSpan {
                            start: strip_start,
                            end: ev_end,
                        });
                    }
                }
            }
            Event::Text(ref t) => {
                if elem_depth == 1
                    && strip_depth == 0
                    && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace())
                {
                    has_remaining_child = true;
                }
            }
            Event::CData(_) | Event::GeneralRef(_) | Event::Comment(_) => {
                has_remaining_child |= elem_depth == 1 && strip_depth == 0;
            }
            _ => {}
        }
    }

    if saw_root && !has_remaining_child {
        return None;
    }
    if patches.is_empty() {
        return Some(xml.to_string());
    }
    match patches.apply(xml) {
        Ok(applied) => Some(applied),
        Err(_) => fallback_on_patch_err.then(|| xml.to_string()),
    }
}

fn is_rpr_local_toggle_or_vert_align_elem(e: &quick_xml::events::BytesStart<'_>) -> bool {
    is_rpr_local_toggle_or_vert_align(e.name().as_ref())
}

fn strip_local_formatting_from_rpr(rpr_xml: &str) -> Option<String> {
    strip_xml_children_by(
        rpr_xml,
        "w:rPr",
        is_rpr_local_toggle_or_vert_align_elem,
        false,
    )
}

fn apply_local_props_to_baseline(
    baseline_rpr: Option<&str>,
    props: &RprLocalProps,
) -> Option<String> {
    if !props.has_any_local_formatting() {
        return baseline_rpr.map(str::to_string);
    }
    let mut extra = String::new();
    if props.bold {
        extra.push_str("<w:b/>");
    }
    if props.bold_cs {
        extra.push_str("<w:bCs/>");
    }
    if props.italic {
        extra.push_str("<w:i/>");
    }
    if props.italic_cs {
        extra.push_str("<w:iCs/>");
    }
    if let Some(u) = &props.underline {
        if u.is_empty() {
            extra.push_str("<w:u/>");
        } else {
            extra.push_str(&format!(
                r#"<w:u w:val="{}"/>"#,
                wordx_span::escape_xml_attr(u)
            ));
        }
    }
    if props.strike {
        extra.push_str("<w:strike/>");
    }
    if props.dstrike {
        extra.push_str("<w:dstrike/>");
    }
    if let Some(va) = &props.vert_align {
        extra.push_str(&format!(
            r#"<w:vertAlign w:val="{}"/>"#,
            wordx_span::escape_xml_attr(va)
        ));
    }
    match baseline_rpr {
        Some(base) if base.ends_with("</w:rPr>") => {
            let prefix = &base[..base.len() - "</w:rPr>".len()];
            Some(format!("{prefix}{extra}</w:rPr>"))
        }
        Some("<w:rPr/>") => Some(format!("<w:rPr>{extra}</w:rPr>")),
        Some(base) => Some(base.to_string()),
        None => Some(format!("<w:rPr>{extra}</w:rPr>")),
    }
}

fn pick_majority_rpr<'a>(weighted: &[(Option<&'a str>, usize)]) -> Option<Option<&'a str>> {
    let mut counts: Vec<(Option<&'a str>, usize)> = Vec::new();
    for &(rpr, weight) in weighted {
        if let Some(entry) = counts.iter_mut().find(|(k, _)| *k == rpr) {
            entry.1 += weight;
        } else {
            counts.push((rpr, weight));
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(_, w)| w)
        .map(|(rpr, _)| rpr)
}

fn compute_baseline_rpr<'a, I>(runs: I) -> Option<String>
where
    I: IntoIterator<Item = &'a EditableRun>,
{
    let mut clean_non_toggle: Vec<(Option<&'a str>, usize)> = Vec::new();
    let mut non_vert_align: Vec<(Option<&'a str>, usize)> = Vec::new();
    let mut all_runs: Vec<(Option<&'a str>, usize)> = Vec::new();

    for r in runs {
        let weight = r.text.len().max(1);
        let rpr = r.rpr_xml.as_deref();
        all_runs.push((rpr, weight));
        let props = parse_rpr_local_props(rpr);
        if props.vert_align.is_none() {
            non_vert_align.push((rpr, weight));
            if !rpr_contains_any_local_tag(rpr) {
                clean_non_toggle.push((rpr, weight));
            }
        }
    }

    if let Some(winner) = pick_majority_rpr(&clean_non_toggle) {
        return winner.map(str::to_string);
    }
    if let Some(winner) = pick_majority_rpr(&non_vert_align) {
        return winner.and_then(strip_local_formatting_from_rpr);
    }
    pick_majority_rpr(&all_runs).and_then(|r| r.and_then(strip_local_formatting_from_rpr))
}

fn uniform_rpr_in_slice<'a, I>(runs: I, m_start: usize, m_end: usize) -> Option<Option<&'a str>>
where
    I: IntoIterator<Item = (&'a EditableRun, usize, usize)>,
{
    let mut seen: Option<Option<&'a str>> = None;
    for (r, rs, re) in runs {
        if re <= m_start || rs >= m_end {
            continue;
        }
        let rpr = r.rpr_xml.as_deref();
        match seen {
            None => seen = Some(rpr),
            Some(prev) if prev == rpr => {}
            Some(_) => return None,
        }
    }
    seen
}

fn resolve_match_base_rpr<'a, I>(
    runs: I,
    m_start: usize,
    m_end: usize,
    baseline_rpr: Option<&str>,
) -> Option<String>
where
    I: IntoIterator<Item = (&'a EditableRun, usize, usize)>,
{
    let mut overlapping: Vec<Option<&'a str>> = Vec::new();
    for (r, rs, re) in runs {
        if re <= m_start || rs >= m_end {
            continue;
        }
        overlapping.push(r.rpr_xml.as_deref());
    }
    let Some(&first) = overlapping.first() else {
        return baseline_rpr.map(str::to_string);
    };
    if overlapping.iter().all(|&rpr| rpr == first) {
        return first.map(str::to_string);
    }
    let mut shared = parse_rpr_local_props(first);
    for &rpr in &overlapping[1..] {
        let p = parse_rpr_local_props(rpr);
        shared.bold &= p.bold;
        shared.bold_cs &= p.bold_cs;
        shared.italic &= p.italic;
        shared.italic_cs &= p.italic_cs;
        if shared.underline != p.underline {
            shared.underline = None;
        }
        shared.strike &= p.strike;
        shared.dstrike &= p.dstrike;
        if shared.vert_align != p.vert_align {
            shared.vert_align = None;
        }
    }
    apply_local_props_to_baseline(baseline_rpr, &shared)
}

fn resolve_insert_plain_rpr(
    left_rpr: Option<&str>,
    right_rpr: Option<&str>,
    uniform_match_rpr: Option<Option<&str>>,
    baseline_rpr: Option<&str>,
) -> Option<String> {
    if let Some(uniform) = uniform_match_rpr {
        return uniform.map(str::to_string);
    }
    let shared = if left_rpr.is_some() && right_rpr.is_some() {
        let l_props = parse_rpr_local_props(left_rpr);
        let r_props = parse_rpr_local_props(right_rpr);
        RprLocalProps {
            bold: l_props.bold && r_props.bold,
            bold_cs: l_props.bold_cs && r_props.bold_cs,
            italic: l_props.italic && r_props.italic,
            italic_cs: l_props.italic_cs && r_props.italic_cs,
            underline: if l_props.underline.is_some() && l_props.underline == r_props.underline {
                l_props.underline
            } else {
                None
            },
            strike: l_props.strike && r_props.strike,
            dstrike: l_props.dstrike && r_props.dstrike,
            vert_align: if l_props.vert_align.is_some() && l_props.vert_align == r_props.vert_align
            {
                l_props.vert_align
            } else {
                None
            },
        }
    } else {
        RprLocalProps::default()
    };
    apply_local_props_to_baseline(baseline_rpr, &shared)
}

fn resolve_post_math_plain_rpr(
    right_rpr: Option<&str>,
    uniform_match_rpr: Option<Option<&str>>,
    baseline_rpr: Option<&str>,
) -> Option<String> {
    match right_rpr {
        Some(rr) => {
            if let Some(Some(uniform)) = uniform_match_rpr
                && uniform == rr
                && parse_rpr_local_props(Some(rr)).vert_align.is_none()
            {
                return Some(rr.to_string());
            }
            let rp = parse_rpr_local_props(Some(rr));
            if rp.has_any_local_formatting() {
                strip_local_formatting_from_rpr(rr).or_else(|| baseline_rpr.map(str::to_string))
            } else {
                Some(rr.to_string())
            }
        }
        None => baseline_rpr.map(str::to_string),
    }
}

fn flush_plain_buf(pbuf: &mut String, rbuf: &mut String, plain_rpr: Option<&str>) {
    if !pbuf.is_empty() {
        rbuf.push_str(&build_run_with_rpr(plain_rpr, pbuf, false));
        pbuf.clear();
    }
}

fn flush_styled_buf(
    sbuf: &mut Option<(String, bool, bool, bool, bool)>,
    rbuf: &mut String,
    styled_base: &RunStyle,
) {
    if let Some((text, bold, italic, sup, sub)) = sbuf.take()
        && !text.is_empty()
    {
        let rb = RunBuilder::from_style(text, styled_base)
            .bold(bold)
            .italic(italic)
            .superscript(sup)
            .subscript(sub);
        rbuf.push_str(&rb.build_xml());
    }
}

fn flush_ins_runs(
    rbuf: &mut String,
    dst: &mut String,
    builder: &mut TrackChangeBuilder,
) -> Result<(), ReviewError> {
    if !rbuf.is_empty() {
        dst.push_str(&builder.wrap_insertion(rbuf)?);
        rbuf.clear();
    }
    Ok(())
}

fn flush_preserved_buf(pbuf: &mut Option<(Option<String>, String)>, rbuf: &mut String) {
    if let Some((rpr, text)) = pbuf.take()
        && !text.is_empty()
    {
        rbuf.push_str(&build_run_with_rpr(rpr.as_deref(), &text, false));
    }
}

#[derive(Debug, Clone)]
struct VertAlignSubRun {
    text: String,
    rpr_xml: Option<String>,
}

#[derive(Debug, Clone)]
struct PreservedVertAlignSpan {
    text: String,
    vert_align: String,
    old_start: usize,
    old_end: usize,
    sub_runs: Vec<VertAlignSubRun>,
}

#[derive(Debug, Default)]
pub(crate) struct VertAlignTracker {
    old_reduced_runs: usize,
    new_reduced_runs: usize,
    affected_runs: Vec<VertAlignRunInfo>,
}

impl VertAlignTracker {
    fn record_reduction(&mut self, old_spans: &[PreservedVertAlignSpan], new_count: usize) {
        if new_count < old_spans.len() {
            self.old_reduced_runs += old_spans.len();
            self.new_reduced_runs += new_count;
            for sp in old_spans {
                self.affected_runs.push(VertAlignRunInfo {
                    vert_align: sp.vert_align.clone(),
                    text: sp.text.clone(),
                });
            }
        }
    }

    fn into_warnings(self, para_idx: usize, plain_mode: bool) -> Vec<VertAlignWarning> {
        if self.old_reduced_runs <= self.new_reduced_runs {
            return Vec::new();
        }
        let preview = self
            .affected_runs
            .iter()
            .take(4)
            .map(|r| format!("{} '{}'", r.vert_align, r.text))
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if self.affected_runs.len() > 4 {
            format!(" (+{} more)", self.affected_runs.len() - 4)
        } else {
            String::new()
        };
        let message = format!(
            "p{para_idx}: replacement reduced inline <w:vertAlign> runs from {} to {} (affected: {preview}{suffix}); pass --preserve-vert-align or use ^sup^/~sub~ markup without --plain",
            self.old_reduced_runs, self.new_reduced_runs
        );
        vec![VertAlignWarning {
            code: "VERT_ALIGN_FLATTENED".to_string(),
            para_idx,
            old_vert_align_runs: self.old_reduced_runs,
            new_vert_align_runs: self.new_reduced_runs,
            plain_mode,
            affected_runs: self.affected_runs,
            message,
        }]
    }
}

fn collect_vert_align_spans_in_slice<'a, I>(
    runs: I,
    m_start: usize,
    m_end: usize,
) -> Vec<PreservedVertAlignSpan>
where
    I: IntoIterator<Item = (&'a EditableRun, usize, usize)>,
{
    let mut spans: Vec<PreservedVertAlignSpan> = Vec::new();
    for (r, rs, re) in runs {
        if re <= m_start || rs >= m_end {
            continue;
        }
        let ss = m_start.saturating_sub(rs);
        let se = m_end.min(re) - rs;
        if ss >= se {
            continue;
        }
        let local_start = rs + ss - m_start;
        let local_end = rs + se - m_start;
        let slice_text = &r.text[ss..se];
        let Some(va) = parse_rpr_local_props(r.rpr_xml.as_deref()).vert_align else {
            continue;
        };
        if let Some(last) = spans.last_mut()
            && last.vert_align == va
            && last.old_end == local_start
        {
            last.text.push_str(slice_text);
            last.old_end = local_end;
            last.sub_runs.push(VertAlignSubRun {
                text: slice_text.to_string(),
                rpr_xml: r.rpr_xml.clone(),
            });
        } else {
            spans.push(PreservedVertAlignSpan {
                text: slice_text.to_string(),
                vert_align: va,
                old_start: local_start,
                old_end: local_end,
                sub_runs: vec![VertAlignSubRun {
                    text: slice_text.to_string(),
                    rpr_xml: r.rpr_xml.clone(),
                }],
            });
        }
    }
    spans
}

fn count_non_deleted_vert_align_spans_in_xml(xml: &str) -> usize {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    if !xml.contains("vertAlign") {
        return 0;
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut del_depth: usize = 0;
    let mut math_depth: usize = 0;
    let mut fallback_depth: usize = 0;
    let mut in_run = false;
    let mut in_rpr = false;
    let mut in_text = false;
    let mut cur_vert_align: Option<String> = None;
    let mut cur_has_text = false;
    let mut prev_vert_align: Option<String> = None;
    let mut count: usize = 0;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                match qn.as_ref() {
                    "mc:Fallback" => fallback_depth += 1,
                    _ if fallback_depth > 0 => {}
                    "w:del" | "w:moveFrom" => {
                        del_depth += 1;
                        prev_vert_align = None;
                    }
                    "m:oMath" | "m:oMathPara" => {
                        math_depth += 1;
                        prev_vert_align = None;
                    }
                    _ if del_depth > 0 || math_depth > 0 => {}
                    "w:r" => {
                        in_run = true;
                        in_rpr = false;
                        in_text = false;
                        cur_vert_align = None;
                        cur_has_text = false;
                    }
                    "w:rPr" if in_run => in_rpr = true,
                    "w:vertAlign" if in_run && in_rpr => {
                        let mut va = None;
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "w:val" {
                                let v = wordx_span::decode_attr_value(&a)
                                    .map(|s| s.into_owned())
                                    .unwrap_or_else(|_| a.value.to_string());
                                if v.eq_ignore_ascii_case("superscript") {
                                    va = Some("superscript".to_string());
                                } else if v.eq_ignore_ascii_case("subscript") {
                                    va = Some("subscript".to_string());
                                }
                            }
                        }
                        cur_vert_align = va;
                    }
                    "w:t" if in_run && !in_rpr => in_text = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || del_depth > 0 || math_depth > 0 {
                    continue;
                }
                if in_run && in_rpr && e.name().as_ref() == "w:vertAlign" {
                    let mut va = None;
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            let v = wordx_span::decode_attr_value(&a)
                                .map(|s| s.into_owned())
                                .unwrap_or_else(|_| a.value.to_string());
                            if v.eq_ignore_ascii_case("superscript") {
                                va = Some("superscript".to_string());
                            } else if v.eq_ignore_ascii_case("subscript") {
                                va = Some("subscript".to_string());
                            }
                        }
                    }
                    cur_vert_align = va;
                }
            }
            Ok(Event::Text(ref t)) => {
                if in_run && in_text && !t.as_ref().is_empty() {
                    cur_has_text = true;
                }
            }
            Ok(Event::GeneralRef(_)) | Ok(Event::CData(_)) => {
                if in_run && in_text {
                    cur_has_text = true;
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                match qn.as_ref() {
                    "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                    _ if fallback_depth > 0 => {}
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "m:oMath" | "m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                    _ if del_depth > 0 || math_depth > 0 => {}
                    "w:rPr" if in_run => in_rpr = false,
                    "w:t" if in_run => in_text = false,
                    "w:r" if in_run => {
                        in_run = false;
                        in_rpr = false;
                        in_text = false;
                        if cur_has_text {
                            if let Some(va) = cur_vert_align.take() {
                                if prev_vert_align.as_deref() != Some(va.as_str()) {
                                    count += 1;
                                    prev_vert_align = Some(va);
                                }
                            } else {
                                prev_vert_align = None;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
        }
    }
    count
}

fn is_signed_exponent_token(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some('\u{2212}' | '-' | '+')) && chars.any(|c| c.is_ascii_digit())
}

fn common_suffix_char_count(a: &str, b: &str) -> usize {
    a.chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

fn common_prefix_char_count(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn score_vert_align_candidate(
    old_left: &str,
    old_right: &str,
    token: &str,
    new_left: &str,
    new_right: &str,
    new_pos: usize,
    old_pos: usize,
) -> Option<usize> {
    if token.is_empty() {
        return None;
    }
    let old_left_digit = old_left.chars().last().is_some_and(|c| c.is_ascii_digit());
    let new_left_digit = new_left.chars().last().is_some_and(|c| c.is_ascii_digit());
    if !old_left_digit && new_left_digit {
        return None;
    }
    let old_right_digit = old_right.chars().next().is_some_and(|c| c.is_ascii_digit());
    let new_right_digit = new_right.chars().next().is_some_and(|c| c.is_ascii_digit());
    if !old_right_digit && new_right_digit {
        return None;
    }

    let left_match = common_suffix_char_count(old_left, new_left).min(24);
    let right_match = common_prefix_char_count(old_right, new_right).min(24);
    let old_left_attached = old_left.chars().last().is_some_and(|c| !c.is_whitespace());
    let new_left_attached = new_left.chars().last().is_some_and(|c| !c.is_whitespace());
    let old_right_attached = old_right
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace() && !matches!(c, '.' | ',' | ';' | ':' | ')' | ']'));
    let new_right_attached = new_right
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace() && !matches!(c, '.' | ',' | ';' | ':' | ')' | ']'));

    if is_signed_exponent_token(token) {
        if old_left_attached && !new_left_attached && left_match == 0 && right_match == 0 {
            return None;
        }
        if !old_right_attached && new_right_attached && right_match == 0 {
            return None;
        }
    } else {
        if old_left_attached && !new_left_attached && right_match == 0 {
            return None;
        }
        let anchored = left_match >= 1
            || right_match >= 1
            || (old_left.is_empty() && new_left.is_empty())
            || (old_right.is_empty()
                && new_right.is_empty()
                && old_left_attached == new_left_attached)
            || (token.chars().count() >= 3 && old_left_attached == new_left_attached);
        if !anchored {
            return None;
        }
    }

    let mut score = 1_000usize + 20 * (left_match + right_match) + token.chars().count();
    if old_left.is_empty() && new_left.is_empty() {
        score += 40;
    }
    if old_right.is_empty() && new_right.is_empty() {
        score += 40;
    }
    if old_left_attached == new_left_attached {
        score += 10;
    }
    if old_right_attached == new_right_attached {
        score += 10;
    }
    let dist_penalty = new_pos.abs_diff(old_pos).min(9);
    Some(score.saturating_sub(dist_penalty))
}

fn align_vert_align_spans_across_segments(
    old_slice: &str,
    spans: &[PreservedVertAlignSpan],
    segments: &[&str],
) -> Vec<(usize, usize, usize, usize)> {
    if spans.is_empty() || segments.is_empty() {
        return Vec::new();
    }

    let mut joined = String::new();
    let mut seg_bounds: Vec<(usize, usize, usize)> = Vec::with_capacity(segments.len());
    for (seg_idx, &seg) in segments.iter().enumerate() {
        let s = joined.len();
        joined.push_str(seg);
        let e = joined.len();
        seg_bounds.push((seg_idx, s, e));
    }
    if joined.is_empty() {
        return Vec::new();
    }

    #[derive(Clone, Copy)]
    struct Cand {
        seg_idx: usize,
        local_start: usize,
        local_end: usize,
        global_start: usize,
        global_end: usize,
        score: usize,
    }

    let k = spans.len();
    let mut all_cands: Vec<Vec<Cand>> = Vec::with_capacity(k);
    for span in spans {
        let old_left = &old_slice[..span.old_start];
        let old_right = &old_slice[span.old_end..];
        let occs = find_all_occurrences(&joined, &span.text);
        let mut cands = Vec::new();
        for (gp, gq) in occs {
            let Some(&(seg_idx, seg_s, seg_e)) =
                seg_bounds.iter().find(|&&(_, s, e)| gp >= s && gq <= e)
            else {
                continue;
            };
            let local_start = gp - seg_s;
            let local_end = gq - seg_s;
            let seg_str = &joined[seg_s..seg_e];
            if let Some(score) = score_vert_align_candidate(
                old_left,
                old_right,
                &span.text,
                &seg_str[..local_start],
                &seg_str[local_end..],
                gp,
                span.old_start,
            ) {
                cands.push(Cand {
                    seg_idx,
                    local_start,
                    local_end,
                    global_start: gp,
                    global_end: gq,
                    score,
                });
            }
        }
        all_cands.push(cands);
    }

    // Monotonic DP allowing any subset of `spans` to align non-overlappingly.
    let mut dp: Vec<Vec<(usize, Option<(usize, usize)>)>> = Vec::with_capacity(k);
    let mut best_overall: Option<(usize, usize, usize)> = None; // (total_score, span_idx, cand_idx)

    for j in 0..k {
        let mut layer = Vec::with_capacity(all_cands[j].len());
        for (c_idx, cand) in all_cands[j].iter().enumerate() {
            let mut best_prev_score = 0usize;
            let mut best_prev: Option<(usize, usize)> = None;
            for (prev_j, prev_layer) in dp.iter().enumerate() {
                for (prev_c, &(p_score, _)) in prev_layer.iter().enumerate() {
                    if all_cands[prev_j][prev_c].global_end <= cand.global_start
                        && p_score > best_prev_score
                    {
                        best_prev_score = p_score;
                        best_prev = Some((prev_j, prev_c));
                    }
                }
            }
            let total = best_prev_score + cand.score;
            layer.push((total, best_prev));
            if best_overall.is_none_or(|(b_sc, _, _)| total > b_sc) {
                best_overall = Some((total, j, c_idx));
            }
        }
        dp.push(layer);
    }

    let mut chosen = Vec::new();
    let mut cur = best_overall.map(|(_, j, c)| (j, c));
    while let Some((j, c)) = cur {
        let cand = all_cands[j][c];
        chosen.push((j, cand.seg_idx, cand.local_start, cand.local_end));
        cur = dp[j][c].1;
    }
    chosen.reverse();
    chosen
}

enum ExpandedPiece<'a> {
    Inline(InlinePiece),
    Preserved(&'a PreservedVertAlignSpan),
}

fn expand_inline_pieces_with_preserved<'a>(
    pieces: Vec<InlinePiece>,
    old_slice: &str,
    preserved: &'a [PreservedVertAlignSpan],
) -> Vec<ExpandedPiece<'a>> {
    if preserved.is_empty() {
        return pieces.into_iter().map(ExpandedPiece::Inline).collect();
    }

    let mut plain_piece_indices = Vec::new();
    let mut plain_slices: Vec<&str> = Vec::new();
    for (idx, p) in pieces.iter().enumerate() {
        if let InlinePiece::Run {
            text,
            bold: false,
            italic: false,
            sup: false,
            sub: false,
        } = p
        {
            plain_piece_indices.push(idx);
            plain_slices.push(text.as_str());
        }
    }

    let aligned = align_vert_align_spans_across_segments(old_slice, preserved, &plain_slices);
    if aligned.is_empty() {
        return pieces.into_iter().map(ExpandedPiece::Inline).collect();
    }

    let mut by_piece: BTreeMap<usize, Vec<(usize, usize, usize)>> = BTreeMap::new();
    for (span_idx, plain_pos, ls, le) in aligned {
        let orig_piece_idx = plain_piece_indices[plain_pos];
        by_piece
            .entry(orig_piece_idx)
            .or_default()
            .push((ls, le, span_idx));
    }

    let mut out = Vec::new();
    for (idx, piece) in pieces.into_iter().enumerate() {
        let Some(matches) = by_piece.get(&idx) else {
            out.push(ExpandedPiece::Inline(piece));
            continue;
        };
        let InlinePiece::Run { text, .. } = piece else {
            out.push(ExpandedPiece::Inline(piece));
            continue;
        };
        let mut cursor = 0usize;
        for &(ms, me, span_idx) in matches {
            if ms > cursor {
                out.push(ExpandedPiece::Inline(InlinePiece::Run {
                    text: text[cursor..ms].to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                }));
            }
            out.push(ExpandedPiece::Preserved(&preserved[span_idx]));
            cursor = me;
        }
        if cursor < text.len() {
            out.push(ExpandedPiece::Inline(InlinePiece::Run {
                text: text[cursor..].to_string(),
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            }));
        }
    }
    out
}

/// Overlays font, size, and color attributes from a verbatim `<w:rPr>` onto `default_style`
/// so explicit inline markup (`**bold**`, `*italic*`, `^sup^`, `~sub~`) inherits the matched
/// run's typography instead of reverting to the paragraph's first-run style.
fn overlay_run_style(default_style: &RunStyle, base_rpr: Option<&str>) -> RunStyle {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut style = default_style.clone();
    let Some(rpr_xml) = base_rpr else {
        return style;
    };

    let mut reader = Reader::from_str(rpr_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:rFonts" => {
                    for a in e.attributes().flatten() {
                        let val = wordx_span::decode_attr_value(&a)
                            .map(|v| v.into_owned())
                            .unwrap_or_else(|_| a.value.to_string());
                        if val.is_empty() {
                            continue;
                        }
                        match a.key.as_ref() {
                            "w:ascii" | "w:hAnsi" => style.font = val,
                            "w:eastAsia" => style.east_asia_font = Some(val),
                            _ => {}
                        }
                    }
                }
                "w:sz" => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val"
                            && let Ok(v) = a.value.parse::<u16>()
                        {
                            style.size_half_pt = v;
                        }
                    }
                }
                "w:color" => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            let val = wordx_span::decode_attr_value(&a)
                                .map(|v| v.into_owned())
                                .unwrap_or_else(|_| a.value.to_string());
                            if val.eq_ignore_ascii_case("auto") || val.is_empty() {
                                style.color = None;
                            } else {
                                style.color = Some(val);
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(_) => {}
        }
    }
    style
}

fn replacement_contains_math(text: &str, mode: RichMode) -> Result<bool, ReviewError> {
    if mode == RichMode::Plain {
        return Ok(false);
    }
    let pieces = parse_inline_markup(text)?;
    Ok(pieces
        .iter()
        .any(|p| matches!(p, InlinePiece::Math(_) | InlinePiece::DisplayMath(_))))
}

#[allow(clippy::too_many_arguments)]
fn compile_inline_with_rpr_and_preserved(
    text: &str,
    base_rpr: Option<&str>,
    default_style: &RunStyle,
    mode: RichMode,
    mut track: Option<&mut TrackChangeBuilder>,
    old_slice: &str,
    preserved: &[PreservedVertAlignSpan],
) -> Result<String, ReviewError> {
    if text.is_empty() {
        return Ok(String::new());
    }

    if mode == RichMode::Plain && preserved.is_empty() {
        let run_xml = build_run_with_rpr(base_rpr, text, false);
        return match track {
            Some(tb) => tb.wrap_insertion(&run_xml),
            None => Ok(run_xml),
        };
    }

    let raw_pieces = if mode == RichMode::Plain {
        vec![InlinePiece::Run {
            text: text.to_string(),
            bold: false,
            italic: false,
            sup: false,
            sub: false,
        }]
    } else {
        parse_inline_markup(text)?
    };
    let expanded = expand_inline_pieces_with_preserved(raw_pieces, old_slice, preserved);
    let styled_base = overlay_run_style(default_style, base_rpr);
    let mut out = String::new();
    let mut buffered_runs = String::new();

    let flush_runs = |buf: &mut String,
                      out: &mut String,
                      track: &mut Option<&mut TrackChangeBuilder>|
     -> Result<(), ReviewError> {
        if buf.is_empty() {
            return Ok(());
        }
        match track.as_deref_mut() {
            Some(tb) => out.push_str(&tb.wrap_insertion(buf)?),
            None => out.push_str(buf),
        }
        buf.clear();
        Ok(())
    };

    for item in expanded {
        match item {
            ExpandedPiece::Inline(InlinePiece::Run {
                text,
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            }) => {
                if !text.is_empty() {
                    buffered_runs.push_str(&build_run_with_rpr(base_rpr, &text, false));
                }
            }
            ExpandedPiece::Inline(InlinePiece::Run {
                text,
                bold,
                italic,
                sup,
                sub,
            }) => {
                if text.is_empty() {
                    continue;
                }
                let rb = RunBuilder::from_style(text, &styled_base)
                    .bold(bold)
                    .italic(italic)
                    .superscript(sup)
                    .subscript(sub);
                buffered_runs.push_str(&rb.build_xml());
            }
            ExpandedPiece::Preserved(span) => {
                for sub_run in &span.sub_runs {
                    if !sub_run.text.is_empty() {
                        buffered_runs.push_str(&build_run_with_rpr(
                            sub_run.rpr_xml.as_deref(),
                            &sub_run.text,
                            false,
                        ));
                    }
                }
            }
            ExpandedPiece::Inline(InlinePiece::Math(latex)) => {
                flush_runs(&mut buffered_runs, &mut out, &mut track)?;
                out.push_str(&compile_omml_piece(&latex, false)?);
            }
            ExpandedPiece::Inline(InlinePiece::DisplayMath(latex)) => {
                flush_runs(&mut buffered_runs, &mut out, &mut track)?;
                out.push_str(&compile_omml_piece(&latex, true)?);
            }
        }
    }

    flush_runs(&mut buffered_runs, &mut out, &mut track)?;
    Ok(out)
}

fn compile_inline_with_rpr(
    text: &str,
    base_rpr: Option<&str>,
    default_style: &RunStyle,
    mode: RichMode,
    track: Option<&mut TrackChangeBuilder>,
) -> Result<String, ReviewError> {
    compile_inline_with_rpr_and_preserved(text, base_rpr, default_style, mode, track, "", &[])
}

#[derive(Debug, Clone, Copy)]
struct OldDiffTok<'a> {
    text: &'a str,
    start: usize,
    end: usize,
    flags: RprStyleFlags,
    mixed: bool,
}

#[derive(Debug, Clone)]
enum RichDiffTok {
    Plain(String),
    Styled {
        text: String,
        bold: bool,
        italic: bool,
        sup: bool,
        sub: bool,
    },
    PreservedVertAlign {
        text: String,
        sup: bool,
        sub: bool,
        rpr_xml: Option<String>,
    },
    Math(String),
    DisplayMath(String),
}

fn build_old_diff_tokens<'a, 'b, G>(
    old_slice: &'b str,
    preserve_vert_align: bool,
    rpr_at_old_offset: &G,
) -> Vec<OldDiffTok<'b>>
where
    G: Fn(usize) -> Option<Option<&'a str>>,
{
    let raw_old_toks = tokenize_for_diff(old_slice);
    let old_offs = token_offsets(old_slice, &raw_old_toks);
    let mut old_toks = Vec::with_capacity(raw_old_toks.len());

    for (&tok, &(ts, te)) in raw_old_toks.iter().zip(old_offs.iter()) {
        if !preserve_vert_align {
            let first_rpr = rpr_at_old_offset(ts).flatten();
            let first_flags = parse_rpr_local_props(first_rpr).style_flags();
            let mut mixed = false;
            let mut pos = ts;
            for ch in tok.chars() {
                if pos > ts {
                    let rpr = rpr_at_old_offset(pos).flatten();
                    if parse_rpr_local_props(rpr).style_flags() != first_flags {
                        mixed = true;
                        break;
                    }
                }
                pos += ch.len_utf8();
            }
            old_toks.push(OldDiffTok {
                text: tok,
                start: ts,
                end: te,
                flags: first_flags,
                mixed,
            });
            continue;
        }

        let mut sub_start = ts;
        let mut cur_flags = parse_rpr_local_props(rpr_at_old_offset(ts).flatten()).style_flags();
        let mut mixed = false;
        let mut pos = ts;
        for ch in tok.chars() {
            let char_flags = parse_rpr_local_props(rpr_at_old_offset(pos).flatten()).style_flags();
            if pos > sub_start {
                if (char_flags.sup, char_flags.sub) != (cur_flags.sup, cur_flags.sub) {
                    old_toks.push(OldDiffTok {
                        text: &old_slice[sub_start..pos],
                        start: sub_start,
                        end: pos,
                        flags: cur_flags,
                        mixed,
                    });
                    sub_start = pos;
                    cur_flags = char_flags;
                    mixed = false;
                } else if char_flags != cur_flags {
                    mixed = true;
                }
            }
            pos += ch.len_utf8();
        }
        old_toks.push(OldDiffTok {
            text: &old_slice[sub_start..te],
            start: sub_start,
            end: te,
            flags: cur_flags,
            mixed,
        });
    }
    old_toks
}

fn build_rich_diff_tokens_with_preserved(
    new_text: &str,
    mode: RichMode,
    old_slice: &str,
    preserved: &[PreservedVertAlignSpan],
) -> Result<Vec<RichDiffTok>, ReviewError> {
    if mode == RichMode::Plain && preserved.is_empty() {
        return Ok(tokenize_for_diff(new_text)
            .into_iter()
            .map(|t| RichDiffTok::Plain(t.to_string()))
            .collect());
    }
    let raw_pieces = if mode == RichMode::Plain {
        vec![InlinePiece::Run {
            text: new_text.to_string(),
            bold: false,
            italic: false,
            sup: false,
            sub: false,
        }]
    } else {
        parse_inline_markup(new_text)?
    };
    let expanded = expand_inline_pieces_with_preserved(raw_pieces, old_slice, preserved);
    let mut out = Vec::new();
    for item in expanded {
        match item {
            ExpandedPiece::Inline(InlinePiece::Run {
                text,
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            }) => {
                for tok in tokenize_for_diff(&text) {
                    out.push(RichDiffTok::Plain(tok.to_string()));
                }
            }
            ExpandedPiece::Inline(InlinePiece::Run {
                text,
                bold,
                italic,
                sup,
                sub,
            }) => {
                for tok in tokenize_for_diff(&text) {
                    out.push(RichDiffTok::Styled {
                        text: tok.to_string(),
                        bold,
                        italic,
                        sup,
                        sub,
                    });
                }
            }
            ExpandedPiece::Preserved(span) => {
                let sup = span.vert_align == "superscript";
                let sub = span.vert_align == "subscript";
                for sub_run in &span.sub_runs {
                    for tok in tokenize_for_diff(&sub_run.text) {
                        out.push(RichDiffTok::PreservedVertAlign {
                            text: tok.to_string(),
                            sup,
                            sub,
                            rpr_xml: sub_run.rpr_xml.clone(),
                        });
                    }
                }
            }
            ExpandedPiece::Inline(InlinePiece::Math(latex)) => out.push(RichDiffTok::Math(latex)),
            ExpandedPiece::Inline(InlinePiece::DisplayMath(latex)) => {
                out.push(RichDiffTok::DisplayMath(latex));
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn emit_word_diff_tracked_rich<'a, F, G>(
    old_slice: &str,
    new_text: &str,
    mode: RichMode,
    default_style: &RunStyle,
    baseline_rpr: Option<&str>,
    uniform_match_rpr: Option<Option<&'a str>>,
    left_outer_rpr: Option<&'a str>,
    right_outer_rpr: Option<&'a str>,
    preserved: &[PreservedVertAlignSpan],
    emit_old_range: F,
    rpr_at_old_offset: G,
    tb: &mut TrackChangeBuilder,
) -> Result<String, ReviewError>
where
    F: Fn(usize, usize, bool) -> String,
    G: Fn(usize) -> Option<Option<&'a str>>,
{
    let old_toks = build_old_diff_tokens(old_slice, !preserved.is_empty(), &rpr_at_old_offset);
    let new_toks = build_rich_diff_tokens_with_preserved(new_text, mode, old_slice, preserved)?;
    let is_uniform_match = uniform_match_rpr.is_some();

    let spans = diff_token_slices(
        &old_toks,
        &new_toks,
        |old_tok, new_tok| {
            if old_tok.mixed {
                return false;
            }
            match new_tok {
                RichDiffTok::Plain(ns) => {
                    if old_tok.text != ns {
                        return false;
                    }
                    match mode {
                        RichMode::Markup => {
                            !old_tok.flags.bold
                                && !old_tok.flags.italic
                                && !old_tok.flags.sup
                                && !old_tok.flags.sub
                        }
                        RichMode::Plain => {
                            is_uniform_match || (!old_tok.flags.sup && !old_tok.flags.sub)
                        }
                    }
                }
                RichDiffTok::Styled {
                    text,
                    bold,
                    italic,
                    sup,
                    sub,
                } => {
                    old_tok.text == text
                        && old_tok.flags
                            == RprStyleFlags {
                                bold: *bold,
                                italic: *italic,
                                sup: *sup,
                                sub: *sub,
                            }
                }
                RichDiffTok::PreservedVertAlign {
                    text,
                    sup,
                    sub,
                    rpr_xml,
                } => {
                    old_tok.text == text
                        && old_tok.flags.sup == *sup
                        && old_tok.flags.sub == *sub
                        && old_tok.flags == parse_rpr_local_props(rpr_xml.as_deref()).style_flags()
                }
                RichDiffTok::Math(_) | RichDiffTok::DisplayMath(_) => false,
            }
        },
        |slice| {
            slice
                .iter()
                .all(|t| t.text.chars().all(char::is_whitespace))
        },
    );

    let mut out = String::new();
    let mut last_old_pos = 0usize;

    for (span_idx, span) in spans.iter().enumerate() {
        match *span {
            DiffSpan::Equal {
                old_start, old_end, ..
            } => {
                let bs = old_toks[old_start].start;
                let be = old_toks[old_end - 1].end;
                out.push_str(&emit_old_range(bs, be, false));
                last_old_pos = be;
            }
            DiffSpan::Delete { old_start, old_end } => {
                let bs = old_toks[old_start].start;
                let be = old_toks[old_end - 1].end;
                let del_inner = emit_old_range(bs, be, true);
                if !del_inner.is_empty() {
                    out.push_str(&tb.wrap_deletion(&del_inner)?);
                }
                last_old_pos = be;
            }
            DiffSpan::Insert { new_start, new_end } => {
                let left_rpr = if last_old_pos > 0 {
                    rpr_at_old_offset(last_old_pos - 1).flatten()
                } else {
                    left_outer_rpr
                };
                let next_old_pos = spans[span_idx + 1..].iter().find_map(|s| match *s {
                    DiffSpan::Equal { old_start, .. } | DiffSpan::Delete { old_start, .. } => {
                        Some(old_toks[old_start].start)
                    }
                    DiffSpan::Insert { .. } => None,
                });
                let right_rpr = match next_old_pos {
                    Some(pos) => rpr_at_old_offset(pos).flatten(),
                    None => right_outer_rpr,
                };

                let mut active_plain_rpr =
                    resolve_insert_plain_rpr(left_rpr, right_rpr, uniform_match_rpr, baseline_rpr);
                let mut active_styled_base =
                    overlay_run_style(default_style, active_plain_rpr.as_deref());
                let mut buffered_runs = String::new();
                let mut plain_buf = String::new();
                let mut styled_buf: Option<(String, bool, bool, bool, bool)> = None;
                let mut preserved_buf: Option<(Option<String>, String)> = None;

                for tok in &new_toks[new_start..new_end] {
                    match tok {
                        RichDiffTok::Plain(s) => {
                            flush_styled_buf(
                                &mut styled_buf,
                                &mut buffered_runs,
                                &active_styled_base,
                            );
                            flush_preserved_buf(&mut preserved_buf, &mut buffered_runs);
                            plain_buf.push_str(s);
                        }
                        RichDiffTok::Styled {
                            text,
                            bold,
                            italic,
                            sup,
                            sub,
                        } => {
                            flush_plain_buf(
                                &mut plain_buf,
                                &mut buffered_runs,
                                active_plain_rpr.as_deref(),
                            );
                            flush_preserved_buf(&mut preserved_buf, &mut buffered_runs);
                            match &mut styled_buf {
                                Some((buf, b, i, sp, sb))
                                    if *b == *bold
                                        && *i == *italic
                                        && *sp == *sup
                                        && *sb == *sub =>
                                {
                                    buf.push_str(text);
                                }
                                _ => {
                                    flush_styled_buf(
                                        &mut styled_buf,
                                        &mut buffered_runs,
                                        &active_styled_base,
                                    );
                                    styled_buf = Some((text.clone(), *bold, *italic, *sup, *sub));
                                }
                            }
                        }
                        RichDiffTok::PreservedVertAlign { text, rpr_xml, .. } => {
                            flush_plain_buf(
                                &mut plain_buf,
                                &mut buffered_runs,
                                active_plain_rpr.as_deref(),
                            );
                            flush_styled_buf(
                                &mut styled_buf,
                                &mut buffered_runs,
                                &active_styled_base,
                            );
                            match &mut preserved_buf {
                                Some((prev_rpr, buf)) if prev_rpr == rpr_xml => {
                                    buf.push_str(text);
                                }
                                _ => {
                                    flush_preserved_buf(&mut preserved_buf, &mut buffered_runs);
                                    preserved_buf = Some((rpr_xml.clone(), text.clone()));
                                }
                            }
                        }
                        RichDiffTok::Math(latex) => {
                            flush_plain_buf(
                                &mut plain_buf,
                                &mut buffered_runs,
                                active_plain_rpr.as_deref(),
                            );
                            flush_styled_buf(
                                &mut styled_buf,
                                &mut buffered_runs,
                                &active_styled_base,
                            );
                            flush_preserved_buf(&mut preserved_buf, &mut buffered_runs);
                            flush_ins_runs(&mut buffered_runs, &mut out, tb)?;
                            out.push_str(&compile_omml_piece(latex, false)?);
                            active_plain_rpr = resolve_post_math_plain_rpr(
                                right_rpr,
                                uniform_match_rpr,
                                baseline_rpr,
                            );
                            active_styled_base =
                                overlay_run_style(default_style, active_plain_rpr.as_deref());
                        }
                        RichDiffTok::DisplayMath(latex) => {
                            flush_plain_buf(
                                &mut plain_buf,
                                &mut buffered_runs,
                                active_plain_rpr.as_deref(),
                            );
                            flush_styled_buf(
                                &mut styled_buf,
                                &mut buffered_runs,
                                &active_styled_base,
                            );
                            flush_preserved_buf(&mut preserved_buf, &mut buffered_runs);
                            flush_ins_runs(&mut buffered_runs, &mut out, tb)?;
                            out.push_str(&compile_omml_piece(latex, true)?);
                            active_plain_rpr = resolve_post_math_plain_rpr(
                                right_rpr,
                                uniform_match_rpr,
                                baseline_rpr,
                            );
                            active_styled_base =
                                overlay_run_style(default_style, active_plain_rpr.as_deref());
                        }
                    }
                }
                flush_plain_buf(
                    &mut plain_buf,
                    &mut buffered_runs,
                    active_plain_rpr.as_deref(),
                );
                flush_styled_buf(&mut styled_buf, &mut buffered_runs, &active_styled_base);
                flush_preserved_buf(&mut preserved_buf, &mut buffered_runs);
                flush_ins_runs(&mut buffered_runs, &mut out, tb)?;
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn emit_match_replacement<'a, F>(
    all_runs: &[(&'a EditableRun, usize, usize)],
    combined_text: &str,
    m_start: usize,
    m_end: usize,
    new_text: &str,
    baseline_rpr: Option<&str>,
    default_style: &RunStyle,
    mode: RichMode,
    can_word_diff: bool,
    preserve_vert_align: bool,
    tb: Option<&mut TrackChangeBuilder>,
    emit_slice: F,
    tracker: &mut VertAlignTracker,
) -> Result<String, ReviewError>
where
    F: Fn(usize, usize, bool) -> String,
{
    let old_spans = collect_vert_align_spans_in_slice(all_runs.iter().copied(), m_start, m_end);
    let uniform_match_rpr = uniform_rpr_in_slice(all_runs.iter().copied(), m_start, m_end);
    let match_rpr = resolve_match_base_rpr(all_runs.iter().copied(), m_start, m_end, baseline_rpr);
    let preserved: &[PreservedVertAlignSpan] = if preserve_vert_align && uniform_match_rpr.is_none()
    {
        &old_spans
    } else {
        &[]
    };
    let old_slice = &combined_text[m_start..m_end];

    let mid_xml = if let Some(tb_ref) = tb {
        if can_word_diff {
            let left_outer_rpr = if m_start > 0 {
                all_runs
                    .iter()
                    .find(|&&(_, rs, re)| (m_start - 1) >= rs && (m_start - 1) < re)
                    .and_then(|&(r, _, _)| r.rpr_xml.as_deref())
            } else {
                None
            };
            let right_outer_rpr = if m_end < combined_text.len() {
                all_runs
                    .iter()
                    .find(|&&(_, rs, re)| m_end >= rs && m_end < re)
                    .and_then(|&(r, _, _)| r.rpr_xml.as_deref())
            } else {
                None
            };
            emit_word_diff_tracked_rich(
                old_slice,
                new_text,
                mode,
                default_style,
                baseline_rpr,
                uniform_match_rpr,
                left_outer_rpr,
                right_outer_rpr,
                preserved,
                |os, oe, is_del| emit_slice(m_start + os, m_start + oe, is_del),
                |local_off| {
                    let target = m_start + local_off;
                    all_runs
                        .iter()
                        .find(|&&(_, rs, re)| target >= rs && target < re)
                        .map(|&(r, _, _)| r.rpr_xml.as_deref())
                },
                tb_ref,
            )?
        } else {
            let del_inner = emit_slice(m_start, m_end, true);
            let del_xml = tb_ref.wrap_deletion(&del_inner)?;
            let ins_xml = compile_inline_with_rpr_and_preserved(
                new_text,
                match_rpr.as_deref(),
                default_style,
                mode,
                Some(tb_ref),
                old_slice,
                preserved,
            )?;
            format!("{del_xml}{ins_xml}")
        }
    } else {
        compile_inline_with_rpr_and_preserved(
            new_text,
            match_rpr.as_deref(),
            default_style,
            mode,
            None,
            old_slice,
            preserved,
        )?
    };

    if !old_spans.is_empty() {
        let new_count = count_non_deleted_vert_align_spans_in_xml(&mid_xml);
        tracker.record_reduction(&old_spans, new_count);
    }

    Ok(mid_xml)
}

fn gap_is_cross_format_safe(gap_xml: &str) -> bool {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(gap_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => return true,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if !matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:proofErr" | "w:noProof" | "w:rPr"
                ) {
                    return false;
                }
            }
            Ok(Event::End(ref e)) => {
                if !matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:proofErr" | "w:noProof" | "w:rPr"
                ) {
                    return false;
                }
            }
            Ok(Event::Text(ref e)) => {
                if !e.as_ref().bytes().all(|b| b.is_ascii_whitespace()) {
                    return false;
                }
            }
            Ok(_) => {}
            Err(_) => {
                // Unbalanced gap XML fragment (e.g. `</w:ins>` closing prev or `<w:ins ...>` opening next):
                // inspect tag names directly without rejecting unbalanced open/close across boundaries.
                return gap_fragment_tags_safe(gap_xml);
            }
        }
    }
}

fn gap_fragment_tags_safe(gap_xml: &str) -> bool {
    let mut rest = gap_xml;
    while let Some(lt) = rest.find('<') {
        if !rest[..lt].trim().is_empty() {
            return false;
        }
        let Some(gt) = rest[lt..].find('>') else {
            return false;
        };
        let tag = rest[lt + 1..lt + gt].trim();
        let tag_name = tag
            .trim_start_matches('/')
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if !matches!(tag_name, "w:ins" | "w:proofErr" | "w:noProof") {
            return false;
        }
        rest = &rest[lt + gt + 1..];
    }
    rest.trim().is_empty()
}

/// Surgically replaces `old_text` inside the selected paragraph while keeping
/// Zotero/EndNote fields, equations, figures, `<w:sdt>` controls, and untouched runs byte-identical.
/// Automatically spans cross-format run boundaries, `<w:proofErr/>` markers, and
/// `<w:ins>` cluster boundaries when no protected barrier sits in between.
pub fn edit_replace_text(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    edit_replace_text_with_opts(
        doc_xml,
        index,
        selector,
        old_text,
        new_text,
        replace_all,
        false,
        opts,
    )
}

/// Same as [`edit_replace_text`], with an opt-in `include_sdt` toggle allowing
/// replacement inside non-citation `<w:sdtContent>` inline controls.
#[allow(clippy::too_many_arguments)]
pub fn edit_replace_text_with_opts(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    include_sdt: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let rt_opts = ReplaceTextOptions {
        base: opts.clone(),
        include_sdt,
        preserve_vert_align: false,
    };
    let (updated, rep) = edit_replace_text_detailed(
        doc_xml,
        index,
        selector,
        old_text,
        new_text,
        replace_all,
        &rt_opts,
    )?;
    Ok((updated, rep.base))
}

/// Appends replacement patches for a single paragraph into `patches` and advances
/// `next_rev_id` without immediately applying `patches` to `doc_xml`.
///
/// Returns `(report, needs_math_ns)` where `needs_math_ns` indicates whether the
/// caller should invoke `wordx_span::ensure_part_xmlns` for `xmlns:m` after applying.
#[allow(clippy::too_many_arguments)]
pub fn edit_replace_text_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    opts: &ReplaceTextOptions,
    patches: &mut PatchSet,
    next_rev_id: &mut u64,
) -> Result<(ReplaceTextReport, bool), ReviewError> {
    if old_text.is_empty() {
        return Err(ReviewError::Edit("old_text cannot be empty".to_string()));
    }

    let para = resolve_paragraph(index, selector)?;
    let mut tb = if opts.base.track_changes {
        Some(TrackChangeBuilder::from_next_id(
            &opts.base.author,
            opts.base.resolved_date(),
            *next_rev_id,
        ))
    } else {
        None
    };

    let patch_start_len = patches.len();
    let mut tracker = VertAlignTracker::default();
    let count = replace_in_para_span_detailed(
        doc_xml,
        para.span,
        index.incoming_complex_fields(para.span.start),
        old_text,
        new_text,
        replace_all,
        opts.include_sdt,
        opts.base.mode,
        opts.base.word_diff,
        opts.preserve_vert_align,
        tb.as_mut(),
        patches,
        &mut tracker,
    )?;

    if count == 0 {
        return Err(ReviewError::Edit(format!(
            "text '{old_text}' not found in any editable segment of p{} (note: fields/math are protected barriers)",
            para.index
        )));
    }

    if let Some(tb) = tb {
        *next_rev_id = tb.next_id();
    }

    let appended_has_math = patches.ops()[patch_start_len..]
        .iter()
        .any(|op| op.replacement.contains("<m:oMath"));
    let needs_math_ns = appended_has_math
        || !index.math_spans.is_empty()
        || (!contains_barrier_token(old_text)
            && replacement_contains_math(new_text, opts.base.mode)?);
    let warnings = tracker.into_warnings(para.index, opts.base.mode == RichMode::Plain);
    Ok((
        ReplaceTextReport {
            base: EditReport {
                action: "replace_text".to_string(),
                para_idx: para.index,
                replacements: count,
                track_changes: opts.base.track_changes,
            },
            warnings,
        },
        needs_math_ns,
    ))
}

/// Same as [`edit_replace_text_with_opts`], honoring [`ReplaceTextOptions`]
/// (including `preserve_vert_align`) and returning [`ReplaceTextReport`] with
/// structured `<w:vertAlign>` diagnostic warnings.
pub fn edit_replace_text_detailed(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    opts: &ReplaceTextOptions,
) -> Result<(String, ReplaceTextReport), ReviewError> {
    let mut patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let (rep, needs_math_ns) = edit_replace_text_into_patches(
        doc_xml,
        index,
        selector,
        old_text,
        new_text,
        replace_all,
        opts,
        &mut patches,
        &mut next_rev_id,
    )?;

    let updated = patches.apply(doc_xml)?;
    let updated = if needs_math_ns || updated.contains("<m:oMath") {
        wordx_span::ensure_part_xmlns(&updated, "xmlns:m", wordx_span::OMML_NS_URI)
            .map_err(|e| ReviewError::Xml(e.to_string()))?
    } else {
        updated
    };
    Ok((updated, rep))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn replace_in_para_span(
    doc_xml: &str,
    para_span: ByteSpan,
    incoming_cf: &[bool],
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    include_sdt: bool,
    mode: RichMode,
    word_diff: bool,
    tb: Option<&mut TrackChangeBuilder>,
    patches: &mut PatchSet,
) -> Result<usize, ReviewError> {
    let mut tracker = VertAlignTracker::default();
    replace_in_para_span_detailed(
        doc_xml,
        para_span,
        incoming_cf,
        old_text,
        new_text,
        replace_all,
        include_sdt,
        mode,
        word_diff,
        false,
        tb,
        patches,
        &mut tracker,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn replace_in_para_span_detailed(
    doc_xml: &str,
    para_span: ByteSpan,
    incoming_cf: &[bool],
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    include_sdt: bool,
    mode: RichMode,
    word_diff: bool,
    preserve_vert_align: bool,
    mut tb: Option<&mut TrackChangeBuilder>,
    patches: &mut PatchSet,
    tracker: &mut VertAlignTracker,
) -> Result<usize, ReviewError> {
    let para_xml = para_span.slice(doc_xml);
    let clusters =
        extract_editable_clusters_with_context(doc_xml, para_span, include_sdt, incoming_cf)?;
    let tpl = extract_para_style_template(para_xml);
    let mut count = 0usize;
    let has_barrier_token = contains_barrier_token(old_text);
    let mut fallback_next_id: Option<u64> = None;

    if !has_barrier_token {
        'cluster_loop: for cluster in &clusters {
            let hay = &cluster.combined_text;
            let mut search_from = 0usize;

            // Collect all non-overlapping matches inside this cluster first,
            // checking that multiple matches in one cluster don't overlap runs.
            let mut match_ranges: Vec<(usize, usize)> = Vec::new();
            while let Some(rel) = hay[search_from..].find(old_text) {
                let m_start = search_from + rel;
                let m_end = m_start + old_text.len();
                match_ranges.push((m_start, m_end));
                search_from = m_end;
                if !replace_all {
                    break;
                }
            }

            if match_ranges.is_empty() {
                continue;
            }

            // Map cluster run byte offsets in combined_text.
            let mut run_offsets: Vec<(usize, usize)> = Vec::with_capacity(cluster.runs.len());
            let mut acc = 0usize;
            for r in &cluster.runs {
                let next = acc + r.text.len();
                run_offsets.push((acc, next));
                acc = next;
            }
            let cluster_baseline_rpr = compute_baseline_rpr(cluster.runs.iter());

            // Group matches by run span; if two matches touch the same boundary run,
            // rebuild the whole cluster cleanly via a single PatchOp on the cluster span.
            if match_ranges.len() == 1 {
                let (m_start, m_end) = match_ranges[0];
                let (span, replacement) = build_single_cluster_replacement(
                    doc_xml,
                    para_xml,
                    cluster,
                    &run_offsets,
                    cluster_baseline_rpr.as_deref(),
                    m_start,
                    m_end,
                    new_text,
                    &tpl.run_style,
                    mode,
                    word_diff,
                    preserve_vert_align,
                    tb.as_deref_mut(),
                    &mut fallback_next_id,
                    tracker,
                )?;
                patches.replace(span, replacement);
                count += 1;
            } else {
                // Multiple matches inside the same cluster: rebuild across the cluster's runs,
                // preserving each run's individual <w:rPr>.
                let cluster_run_triples: Vec<(&EditableRun, usize, usize)> = cluster
                    .runs
                    .iter()
                    .zip(run_offsets.iter())
                    .map(|(r, &(rs, re))| (r, rs, re))
                    .collect();

                if let Some(ins) = &cluster.ins_wrapper {
                    // Close outer <w:ins> only if we need tracked <w:del> or <m:oMath> splitting.
                    let needs_ins_split =
                        tb.is_some() || replacement_contains_math(new_text, mode)?;
                    if needs_ins_split {
                        let mut seeded_id = if tb.is_none() {
                            crate::track::alloc_rev_id_or_seed(
                                None,
                                &mut fallback_next_id,
                                doc_xml,
                                para_xml,
                            )
                        } else {
                            0
                        };
                        crate::track::patch_multi_split_in_ins(
                            cluster,
                            &run_offsets,
                            ins,
                            0,
                            cluster.runs.len() - 1,
                            &match_ranges,
                            tb.as_deref_mut(),
                            &mut seeded_id,
                            |_, (m_start, m_end), tb_opt| {
                                emit_match_replacement(
                                    &cluster_run_triples,
                                    hay,
                                    m_start,
                                    m_end,
                                    new_text,
                                    cluster_baseline_rpr.as_deref(),
                                    &tpl.run_style,
                                    mode,
                                    false,
                                    preserve_vert_align,
                                    tb_opt,
                                    |abs_s, abs_e, is_del| {
                                        emit_cluster_slice(
                                            cluster,
                                            &run_offsets,
                                            abs_s,
                                            abs_e,
                                            is_del,
                                        )
                                    },
                                    tracker,
                                )
                            },
                            patches,
                        )?;
                        if tb.is_none() {
                            fallback_next_id = Some(seeded_id);
                        }
                        count += match_ranges.len();
                        continue 'cluster_loop;
                    }
                }

                let mut rebuilt = String::new();
                let mut cursor = 0usize;
                for (m_start, m_end) in &match_ranges {
                    let seg_before =
                        emit_cluster_slice(cluster, &run_offsets, cursor, *m_start, false);
                    if !seg_before.is_empty() {
                        rebuilt.push_str(&seg_before);
                    }
                    let mid = emit_match_replacement(
                        &cluster_run_triples,
                        hay,
                        *m_start,
                        *m_end,
                        new_text,
                        cluster_baseline_rpr.as_deref(),
                        &tpl.run_style,
                        mode,
                        word_diff,
                        preserve_vert_align,
                        tb.as_deref_mut(),
                        |abs_s, abs_e, is_del| {
                            emit_cluster_slice(cluster, &run_offsets, abs_s, abs_e, is_del)
                        },
                        tracker,
                    )?;
                    rebuilt.push_str(&mid);
                    cursor = *m_end;
                }
                let tail = emit_cluster_slice(cluster, &run_offsets, cursor, hay.len(), false);
                if !tail.is_empty() {
                    rebuilt.push_str(&tail);
                }
                patches.replace(crate::track::cluster_byte_span(cluster), rebuilt);
                count += match_ranges.len();
            }

            if !replace_all {
                break;
            }
        }
    }

    // Cross-cluster fallback when a phrase spans across <w:ins> boundaries
    // without crossing any protected barrier (fields, math, deletions, drawings, tabs).
    if !has_barrier_token && count == 0 && clusters.len() > 1 {
        count = apply_cross_cluster_replace(
            doc_xml,
            para_xml,
            &clusters,
            old_text,
            new_text,
            replace_all,
            &tpl.run_style,
            mode,
            word_diff,
            preserve_vert_align,
            tb.as_deref_mut(),
            &mut fallback_next_id,
            patches,
            tracker,
        )?;
    }

    // Barrier-aware replacement across protected <m:oMath> and citation/field barriers.
    if count == 0 {
        count = apply_barrier_aware_replace(
            doc_xml,
            para_span,
            incoming_cf,
            &clusters,
            old_text,
            new_text,
            replace_all,
            include_sdt,
            &tpl.run_style,
            mode,
            word_diff,
            preserve_vert_align,
            tb,
            &mut fallback_next_id,
            patches,
            tracker,
        )?;
    }

    Ok(count)
}

#[allow(clippy::too_many_arguments)]
fn build_single_cluster_replacement(
    doc_xml: &str,
    para_xml: &str,
    cluster: &EditableCluster,
    run_offsets: &[(usize, usize)],
    cluster_baseline_rpr: Option<&str>,
    m_start: usize,
    m_end: usize,
    new_text: &str,
    default_style: &RunStyle,
    mode: RichMode,
    word_diff: bool,
    preserve_vert_align: bool,
    mut track: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut Option<u64>,
    tracker: &mut VertAlignTracker,
) -> Result<(ByteSpan, String), ReviewError> {
    let first_idx = run_offsets
        .iter()
        .position(|(s, e)| *e > m_start && *s < m_end)
        .ok_or_else(|| ReviewError::Edit("internal run offset mismatch".to_string()))?;
    let last_idx = run_offsets
        .iter()
        .rposition(|(s, e)| *e > m_start && *s < m_end)
        .ok_or_else(|| ReviewError::Edit("internal run offset mismatch".to_string()))?;

    let first_run: &EditableRun = &cluster.runs[first_idx];
    let last_run: &EditableRun = &cluster.runs[last_idx];
    let prefix = &first_run.text[..(m_start - run_offsets[first_idx].0)];
    let suffix = &last_run.text[(m_end - run_offsets[last_idx].0)..];

    let prefix_xml = if prefix.is_empty() {
        String::new()
    } else {
        build_run_with_rpr(first_run.rpr_xml.as_deref(), prefix, false)
    };
    let suffix_xml = if suffix.is_empty() {
        String::new()
    } else {
        build_run_with_rpr(last_run.rpr_xml.as_deref(), suffix, false)
    };

    let cluster_run_triples: Vec<(&EditableRun, usize, usize)> = cluster
        .runs
        .iter()
        .zip(run_offsets.iter())
        .map(|(r, &(rs, re))| (r, rs, re))
        .collect();
    let has_track = track.is_some();
    let can_word_diff = cluster.ins_wrapper.is_none() && word_diff;
    let mid_xml = emit_match_replacement(
        &cluster_run_triples,
        &cluster.combined_text,
        m_start,
        m_end,
        new_text,
        cluster_baseline_rpr,
        default_style,
        mode,
        can_word_diff,
        preserve_vert_align,
        track.as_deref_mut(),
        |abs_s, abs_e, is_del| emit_cluster_slice(cluster, run_offsets, abs_s, abs_e, is_del),
        tracker,
    )?;

    if let Some(ins) = &cluster.ins_wrapper
        && (has_track || mid_xml.contains("<m:oMath"))
    {
        return Ok(crate::track::wrap_split_ins_single_replacement(
            ins,
            first_run.run_span.start,
            last_run.run_span.end,
            &prefix_xml,
            &mid_xml,
            &suffix_xml,
            || {
                crate::track::alloc_rev_id_or_seed(
                    track.as_deref_mut(),
                    fallback_next_id,
                    doc_xml,
                    para_xml,
                )
            },
        ));
    }

    Ok((
        ByteSpan {
            start: first_run.run_span.start,
            end: last_run.run_span.end,
        },
        format!("{prefix_xml}{mid_xml}{suffix_xml}"),
    ))
}

#[derive(Clone)]
struct EditableSegment<'a> {
    clusters: Vec<&'a EditableCluster>,
    flat_runs: Vec<(&'a EditableRun, Option<&'a InsWrapperInfo>, usize, usize)>,
    combined_text: String,
    byte_span: ByteSpan,
    baseline_rpr: Option<String>,
}

fn build_editable_segments<'a>(
    doc_xml: &str,
    clusters: &'a [EditableCluster],
) -> Vec<EditableSegment<'a>> {
    if clusters.is_empty() {
        return Vec::new();
    }
    let mut groups: Vec<&[EditableCluster]> = Vec::new();
    let mut g_start = 0usize;
    for i in 1..clusters.len() {
        let prev_end = clusters[i - 1]
            .runs
            .last()
            .map(|r| r.run_span.end)
            .unwrap_or(0);
        let next_start = clusters[i]
            .runs
            .first()
            .map(|r| r.run_span.start)
            .unwrap_or(0);
        let safe =
            prev_end <= next_start && gap_is_cross_format_safe(&doc_xml[prev_end..next_start]);
        if !safe {
            groups.push(&clusters[g_start..i]);
            g_start = i;
        }
    }
    groups.push(&clusters[g_start..]);

    groups
        .into_iter()
        .filter_map(|group| {
            let mut combined = String::new();
            let mut flat_runs: Vec<(&EditableRun, Option<&InsWrapperInfo>, usize, usize)> =
                Vec::new();
            for c in group {
                for r in &c.runs {
                    let s = combined.len();
                    combined.push_str(&r.text);
                    let e = combined.len();
                    flat_runs.push((r, c.ins_wrapper.as_ref(), s, e));
                }
            }
            let first = flat_runs.first()?.0.run_span.start;
            let last = flat_runs.last()?.0.run_span.end;
            let baseline_rpr = compute_baseline_rpr(flat_runs.iter().map(|&(r, _, _, _)| r));
            Some(EditableSegment {
                clusters: group.iter().collect(),
                flat_runs,
                combined_text: combined,
                byte_span: ByteSpan {
                    start: first,
                    end: last,
                },
                baseline_rpr,
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn apply_segment_replacements(
    doc_xml: &str,
    para_xml: &str,
    segment: &EditableSegment<'_>,
    edits: &[(usize, usize, String)],
    default_style: &RunStyle,
    mode: RichMode,
    word_diff: bool,
    preserve_vert_align: bool,
    mut track: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut Option<u64>,
    patches: &mut PatchSet,
    tracker: &mut VertAlignTracker,
) -> Result<(), ReviewError> {
    if edits.is_empty() {
        return Ok(());
    }

    if segment.clusters.len() == 1 && edits.len() == 1 {
        let cluster = segment.clusters[0];
        let run_offsets: Vec<(usize, usize)> = segment
            .flat_runs
            .iter()
            .map(|&(_, _, rs, re)| (rs, re))
            .collect();
        let (ms, me, ref rep_text) = edits[0];
        let (span, replacement) = build_single_cluster_replacement(
            doc_xml,
            para_xml,
            cluster,
            &run_offsets,
            segment.baseline_rpr.as_deref(),
            ms,
            me,
            rep_text,
            default_style,
            mode,
            word_diff,
            preserve_vert_align,
            track,
            fallback_next_id,
            tracker,
        )?;
        patches.replace(span, replacement);
        return Ok(());
    }

    let flat_runs = &segment.flat_runs;
    let combined = &segment.combined_text;
    let first_ms = edits[0].0;
    let last_me = edits
        .last()
        .ok_or_else(|| ReviewError::Edit("empty segment edit batch".to_string()))?
        .1;
    let first_idx = flat_runs
        .iter()
        .position(|(_, _, s, e)| *e > first_ms && *s < last_me)
        .ok_or_else(|| ReviewError::Edit("internal flat_runs offset mismatch".to_string()))?;
    let last_idx = flat_runs
        .iter()
        .rposition(|(_, _, s, e)| *e > first_ms && *s < last_me)
        .ok_or_else(|| ReviewError::Edit("internal flat_runs offset mismatch".to_string()))?;

    let (first_run, first_ins, f_s, _) = flat_runs[first_idx];
    let (last_run, last_ins, _, l_e) = flat_runs[last_idx];
    let prefix_len = first_ms - f_s;
    let suffix_len = l_e - last_me;

    let any_math = edits.iter().try_fold(false, |acc, (_, _, rep)| {
        Ok::<bool, ReviewError>(acc || replacement_contains_math(rep, mode)?)
    })?;
    let keep_single_ins_intact = segment.clusters.len() == 1
        && segment.clusters[0].ins_wrapper.is_some()
        && track.is_none()
        && !any_math;

    let patch_start = if keep_single_ins_intact {
        first_run.run_span.start
    } else if let Some(ins) = first_ins {
        if prefix_len == 0 && first_run.run_span.start == ins.ins_span.start + ins.open_tag.len() {
            ins.ins_span.start
        } else {
            first_run.run_span.start
        }
    } else {
        first_run.run_span.start
    };
    let patch_end = if keep_single_ins_intact {
        last_run.run_span.end
    } else if let Some(ins) = last_ins {
        if suffix_len == 0 && last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end {
            ins.ins_span.end
        } else {
            last_run.run_span.end
        }
    } else {
        last_run.run_span.end
    };

    let mut out = String::new();
    let mut cursor = f_s;
    let mut open_ins: Option<&InsWrapperInfo> = if keep_single_ins_intact {
        first_ins
    } else if patch_start < first_run.run_span.start {
        None
    } else {
        first_ins
    };
    let group_baseline_rpr = segment.baseline_rpr.as_deref();
    let all_run_triples: Vec<(&EditableRun, usize, usize)> = flat_runs
        .iter()
        .map(|&(r, _, rs, re)| (r, rs, re))
        .collect();
    let slice_runs = &flat_runs[first_idx..=last_idx];

    for (ms, me, rep_text) in edits {
        emit_flat_slice(
            slice_runs,
            &mut out,
            &mut open_ins,
            cursor,
            *ms,
            track.as_deref_mut(),
            fallback_next_id,
            doc_xml,
            para_xml,
        );
        if !keep_single_ins_intact && open_ins.is_some() {
            out.push_str("</w:ins>");
            open_ins = None;
        }
        let can_word_diff = word_diff
            && slice_runs
                .iter()
                .filter(|(_, _, rs, re)| *re > *ms && *rs < *me)
                .all(|(_, r_ins, _, _)| r_ins.is_none());
        let mid = emit_match_replacement(
            &all_run_triples,
            combined,
            *ms,
            *me,
            rep_text,
            group_baseline_rpr,
            default_style,
            mode,
            can_word_diff,
            preserve_vert_align,
            track.as_deref_mut(),
            |abs_s, abs_e, is_del| {
                let mut buf = String::new();
                for &(r, _, rs, re) in slice_runs {
                    if re <= abs_s || rs >= abs_e {
                        continue;
                    }
                    let ss = abs_s.saturating_sub(rs);
                    let se = abs_e.min(re) - rs;
                    if ss < se {
                        buf.push_str(&build_run_with_rpr(
                            r.rpr_xml.as_deref(),
                            &r.text[ss..se],
                            is_del,
                        ));
                    }
                }
                buf
            },
            tracker,
        )?;
        out.push_str(&mid);
        cursor = *me;
    }
    emit_flat_slice(
        slice_runs,
        &mut out,
        &mut open_ins,
        cursor,
        l_e,
        track.as_deref_mut(),
        fallback_next_id,
        doc_xml,
        para_xml,
    );

    if !keep_single_ins_intact {
        // Re-open last_ins if the original </w:ins> remains after patch_end.
        if patch_end == last_run.run_span.end {
            if let Some(ins) = last_ins
                && open_ins.is_none()
            {
                let new_id = crate::track::alloc_rev_id_or_seed(
                    track.as_deref_mut(),
                    fallback_next_id,
                    doc_xml,
                    para_xml,
                );
                out.push_str(&crate::track::reopen_ins_tag_with_id(&ins.open_tag, new_id));
            }
        } else if open_ins.is_some() {
            out.push_str("</w:ins>");
        }
    }

    patches.replace(
        ByteSpan {
            start: patch_start,
            end: patch_end,
        },
        out,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_cross_cluster_replace(
    doc_xml: &str,
    para_xml: &str,
    clusters: &[EditableCluster],
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    default_style: &RunStyle,
    mode: RichMode,
    word_diff: bool,
    preserve_vert_align: bool,
    mut track: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut Option<u64>,
    patches: &mut PatchSet,
    tracker: &mut VertAlignTracker,
) -> Result<usize, ReviewError> {
    let segments = build_editable_segments(doc_xml, clusters);
    let mut total_count = 0usize;
    for seg in &segments {
        if seg.clusters.len() < 2 {
            continue;
        }
        let mut edits = Vec::new();
        let mut search_from = 0usize;
        while let Some(rel) = seg.combined_text[search_from..].find(old_text) {
            let ms = search_from + rel;
            let me = ms + old_text.len();
            edits.push((ms, me, new_text.to_string()));
            search_from = me;
            if !replace_all {
                break;
            }
        }
        if edits.is_empty() {
            continue;
        }
        apply_segment_replacements(
            doc_xml,
            para_xml,
            seg,
            &edits,
            default_style,
            mode,
            word_diff,
            preserve_vert_align,
            track.as_deref_mut(),
            fallback_next_id,
            patches,
            tracker,
        )?;
        total_count += edits.len();
        if !replace_all {
            break;
        }
    }

    Ok(total_count)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarrierToken {
    Math,
    Field,
    Any,
}

impl BarrierToken {
    fn label(self) -> &'static str {
        match self {
            BarrierToken::Math => "{{MATH}}",
            BarrierToken::Field => "{{FIELD}}",
            BarrierToken::Any => "{{BARRIER}}",
        }
    }

    fn matches(self, kind: BarrierKind) -> bool {
        match self {
            BarrierToken::Math => kind == BarrierKind::Math,
            BarrierToken::Field => kind == BarrierKind::Field,
            BarrierToken::Any => true,
        }
    }
}

fn contains_barrier_token(s: &str) -> bool {
    s.contains("{{MATH}}") || s.contains("{{FIELD}}") || s.contains("{{BARRIER}}")
}

struct BarrierPattern {
    pieces: Vec<String>,
    tokens: Vec<BarrierToken>,
}

fn parse_barrier_pattern(input: &str) -> BarrierPattern {
    let mut pieces = Vec::new();
    let mut tokens = Vec::new();
    let mut rest = input;
    loop {
        let mut earliest: Option<(usize, usize, BarrierToken)> = None;
        for (marker, tok) in [
            ("{{MATH}}", BarrierToken::Math),
            ("{{FIELD}}", BarrierToken::Field),
            ("{{BARRIER}}", BarrierToken::Any),
        ] {
            if let Some(pos) = rest.find(marker)
                && earliest.is_none_or(|(best_pos, _, _)| pos < best_pos)
            {
                earliest = Some((pos, marker.len(), tok));
            }
        }
        match earliest {
            Some((pos, mlen, tok)) => {
                pieces.push(rest[..pos].to_string());
                tokens.push(tok);
                rest = &rest[pos + mlen..];
            }
            None => {
                pieces.push(rest.to_string());
                break;
            }
        }
    }
    BarrierPattern { pieces, tokens }
}

#[derive(Clone, Copy)]
enum ParaItem {
    Segment(usize),
    Barrier(usize),
    OpaqueGap,
}

fn starts_with_xml_tag(slice: &str, tag: &str) -> bool {
    slice.strip_prefix(tag).is_some_and(|rest| {
        rest.is_empty()
            || rest.starts_with(' ')
            || rest.starts_with('>')
            || rest.starts_with('/')
            || rest.starts_with('\t')
            || rest.starts_with('\n')
            || rest.starts_with('\r')
    })
}

fn is_transparent_adjacent_barrier(doc_xml: &str, barrier: &ProtectedBarrier) -> bool {
    if barrier.kind != BarrierKind::Other {
        return false;
    }
    let slice = barrier.span.slice(doc_xml);
    starts_with_xml_tag(slice, "<w:del")
        || starts_with_xml_tag(slice, "<w:moveFrom")
        || starts_with_xml_tag(slice, "<w:commentRangeStart")
        || starts_with_xml_tag(slice, "<w:commentRangeEnd")
}

fn build_mode_b_groups(
    doc_xml: &str,
    items: &[ParaItem],
    barriers: &[ProtectedBarrier],
) -> Vec<Vec<ParaItem>> {
    let mut groups: Vec<Vec<ParaItem>> = Vec::new();
    let mut cur: Vec<ParaItem> = Vec::new();

    for (idx, &item) in items.iter().enumerate() {
        match item {
            ParaItem::OpaqueGap => {
                if !cur.is_empty() {
                    groups.push(std::mem::take(&mut cur));
                }
            }
            ParaItem::Segment(_) => {
                cur.push(item);
            }
            ParaItem::Barrier(bi) => {
                if barriers[bi].kind != BarrierKind::Other {
                    if barriers[bi].visible_text.is_empty() {
                        if !cur.is_empty() {
                            groups.push(std::mem::take(&mut cur));
                        }
                    } else {
                        cur.push(item);
                    }
                } else if is_transparent_adjacent_barrier(doc_xml, &barriers[bi]) {
                    let prev_is_seg = matches!(cur.last(), Some(ParaItem::Segment(_)));
                    let next_non_trans = items[idx + 1..].iter().find(|&&it| match it {
                        ParaItem::Barrier(nbi) => {
                            !is_transparent_adjacent_barrier(doc_xml, &barriers[nbi])
                        }
                        _ => true,
                    });
                    let next_is_seg = matches!(next_non_trans, Some(ParaItem::Segment(_)));
                    if prev_is_seg && next_is_seg && !cur.is_empty() {
                        groups.push(std::mem::take(&mut cur));
                    }
                } else if !cur.is_empty() {
                    groups.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

fn interleave_segments_and_barriers(
    segments: &[EditableSegment<'_>],
    barriers: &[ProtectedBarrier],
) -> Vec<ParaItem> {
    let mut items = Vec::new();
    let mut si = 0usize;
    let mut bi = 0usize;
    let mut last_was_segment = false;

    while si < segments.len() || bi < barriers.len() {
        let pick_segment = match (segments.get(si), barriers.get(bi)) {
            (Some(s), Some(b)) => s.byte_span.start <= b.span.start,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if pick_segment {
            if last_was_segment {
                items.push(ParaItem::OpaqueGap);
            }
            items.push(ParaItem::Segment(si));
            si += 1;
            last_was_segment = true;
        } else {
            items.push(ParaItem::Barrier(bi));
            bi += 1;
            last_was_segment = false;
        }
    }
    items
}

enum EnclosingInsPlacement {
    AtStart(usize),
    AtEnd(usize),
    Interior(String),
}

fn find_enclosing_ins_at_offset(
    doc_xml: &str,
    para_span: ByteSpan,
    abs_offset: usize,
) -> Result<Option<EnclosingInsPlacement>, ReviewError> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let base = para_span.start;
    if abs_offset <= base || abs_offset >= para_span.end {
        return Ok(None);
    }
    let rel_target = abs_offset - base;
    let para_xml = para_span.slice(doc_xml);
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut ins_stack: Vec<(usize, String)> = Vec::new();

    let classify = |stack: &[(usize, String)]| -> Option<EnclosingInsPlacement> {
        let (open_rel_start, open_tag) = stack.last()?;
        if rel_target == open_rel_start + open_tag.len() {
            Some(EnclosingInsPlacement::AtStart(base + open_rel_start))
        } else if para_xml[rel_target..].starts_with("</w:ins>") {
            Some(EnclosingInsPlacement::AtEnd(abs_offset + "</w:ins>".len()))
        } else {
            Some(EnclosingInsPlacement::Interior(open_tag.clone()))
        }
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        if ev_start >= rel_target {
            return Ok(classify(&ins_stack));
        }
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return Ok(classify(&ins_stack)),
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth == 0 && qn.as_ref() == "w:ins" {
                    ins_stack.push((ev_start, para_xml[ev_start..ev_end].to_string()));
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 && qn.as_ref() == "w:ins" {
                    ins_stack.pop();
                }
            }
            _ => {}
        }
    }
}

fn barrier_flank_score(old: &str, new: &str) -> usize {
    if old == new {
        return if old.is_empty() {
            5_000
        } else {
            10_000 + old.chars().count()
        };
    }
    let lcp = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let old_rem: String = old.chars().skip(lcp).collect();
    let new_rem: String = new.chars().skip(lcp).collect();
    let lcs = old_rem
        .chars()
        .rev()
        .zip(new_rem.chars().rev())
        .take_while(|(a, b)| a == b)
        .count();
    lcp + lcs
}

fn find_all_occurrences(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if needle.is_empty() {
        return out;
    }
    let mut start = 0usize;
    while start + needle.len() <= haystack.len() {
        if haystack[start..].starts_with(needle) {
            out.push((start, start + needle.len()));
        }
        let Some(ch) = haystack[start..].chars().next() else {
            break;
        };
        start += ch.len_utf8();
    }
    out
}

fn align_barriers_in_new_text(
    o_pieces: &[&str],
    v_texts: &[(&str, BarrierKind)],
    new_text: &str,
) -> Result<Vec<(usize, usize)>, ReviewError> {
    let k = v_texts.len();
    debug_assert_eq!(o_pieces.len(), k + 1);

    let mut all_occs: Vec<Vec<(usize, usize)>> = Vec::with_capacity(k);
    for &(v, kind) in v_texts {
        let occs = find_all_occurrences(new_text, v);
        if occs.is_empty() {
            let kind_name = match kind {
                BarrierKind::Math => "math",
                BarrierKind::Field => "field",
                BarrierKind::Other => "barrier",
            };
            let hint = match kind {
                BarrierKind::Math => "{{MATH}}",
                BarrierKind::Field => "{{FIELD}}",
                BarrierKind::Other => "{{BARRIER}}",
            };
            return Err(ReviewError::Edit(format!(
                "protected {kind_name} barrier '{v}' must remain intact in new_text (or use {hint} placeholders)"
            )));
        }
        all_occs.push(occs);
    }

    // DP over monotonic barrier positions: (best_score, is_tied, prev_occ_idx).
    let mut dp: Vec<Vec<(usize, bool, Option<usize>)>> = Vec::with_capacity(k);
    let mut base_layer = Vec::with_capacity(all_occs[0].len());
    for &(p, _) in &all_occs[0] {
        let sc = barrier_flank_score(o_pieces[0], &new_text[..p]);
        base_layer.push((sc, false, None));
    }
    dp.push(base_layer);

    for j in 1..k {
        let mut layer = Vec::with_capacity(all_occs[j].len());
        for &(p_j, _) in &all_occs[j] {
            let mut best: Option<(usize, bool, usize)> = None;
            for (prev_idx, &(_, q_prev)) in all_occs[j - 1].iter().enumerate() {
                if q_prev > p_j {
                    continue;
                }
                let (prev_score, prev_tied, _) = dp[j - 1][prev_idx];
                if prev_score == usize::MAX {
                    continue;
                }
                let cand = prev_score + barrier_flank_score(o_pieces[j], &new_text[q_prev..p_j]);
                match best {
                    None => best = Some((cand, prev_tied, prev_idx)),
                    Some((b_sc, _, _)) if cand > b_sc => best = Some((cand, prev_tied, prev_idx)),
                    Some((b_sc, ref mut b_tie, _)) if cand == b_sc => {
                        *b_tie = true;
                    }
                    _ => {}
                }
            }
            match best {
                Some((sc, tied, p_idx)) => layer.push((sc, tied, Some(p_idx))),
                None => layer.push((usize::MAX, false, None)),
            }
        }
        dp.push(layer);
    }

    let mut final_best: Option<(usize, bool, usize)> = None;
    for (idx, &(_, q_last)) in all_occs[k - 1].iter().enumerate() {
        let (sc, tied, _) = dp[k - 1][idx];
        if sc == usize::MAX {
            continue;
        }
        let total = sc + barrier_flank_score(o_pieces[k], &new_text[q_last..]);
        match final_best {
            None => final_best = Some((total, tied, idx)),
            Some((b_sc, _, _)) if total > b_sc => final_best = Some((total, tied, idx)),
            Some((b_sc, ref mut b_tie, _)) if total == b_sc => {
                *b_tie = true;
            }
            _ => {}
        }
    }

    let Some((_, tied, mut cur_idx)) = final_best else {
        return Err(ReviewError::Edit(
            "could not align protected math/field barriers monotonically in new_text; use {{MATH}}/{{FIELD}} placeholders"
                .to_string(),
        ));
    };
    if tied {
        return Err(ReviewError::Edit(
            "ambiguous alignment of protected math/field barriers in new_text; use {{MATH}}/{{FIELD}} placeholders to disambiguate"
                .to_string(),
        ));
    }

    let mut positions = vec![(0usize, 0usize); k];
    for j in (0..k).rev() {
        positions[j] = all_occs[j][cur_idx];
        if j > 0 {
            cur_idx = dp[j][cur_idx].2.ok_or_else(|| {
                ReviewError::Edit("internal barrier DP backtrack missing predecessor".to_string())
            })?;
        }
    }
    Ok(positions)
}

#[derive(Default)]
struct BarrierReplacePlan {
    seg_edits: BTreeMap<usize, Vec<(usize, usize, String)>>,
    boundary_inserts: BTreeMap<usize, Vec<(String, Option<String>)>>,
    match_count: usize,
}

impl BarrierReplacePlan {
    #[allow(clippy::too_many_arguments)]
    fn record_match_pieces(
        &mut self,
        segments: &[EditableSegment<'_>],
        barriers: &[ProtectedBarrier],
        left_seg: Option<usize>,
        left_start_in_seg: usize,
        matched_barrier_indices: &[usize],
        mid_segs: &[Option<usize>],
        right_seg: Option<usize>,
        right_end_in_seg: usize,
        o_pieces: &[&str],
        n_pieces: &[&str],
    ) {
        let k = matched_barrier_indices.len();
        let fallback_rpr = left_seg
            .and_then(|s| segments[s].baseline_rpr.clone())
            .or_else(|| right_seg.and_then(|s| segments[s].baseline_rpr.clone()))
            .or_else(|| {
                mid_segs
                    .iter()
                    .flatten()
                    .find_map(|&s| segments[s].baseline_rpr.clone())
            })
            .or_else(|| segments.iter().find_map(|s| s.baseline_rpr.clone()));

        // Piece 0 (leading flank before B_0).
        if o_pieces[0] != n_pieces[0] {
            if !o_pieces[0].is_empty() {
                if let Some(s_idx) = left_seg {
                    let s_len = segments[s_idx].combined_text.len();
                    self.seg_edits.entry(s_idx).or_default().push((
                        left_start_in_seg,
                        s_len,
                        n_pieces[0].to_string(),
                    ));
                }
            } else if !n_pieces[0].is_empty() {
                let offset = barriers[matched_barrier_indices[0]].span.start;
                let rpr = left_seg
                    .and_then(|s| segments[s].baseline_rpr.clone())
                    .or_else(|| fallback_rpr.clone());
                self.boundary_inserts
                    .entry(offset)
                    .or_default()
                    .push((n_pieces[0].to_string(), rpr));
            }
        }

        // Interior pieces 1..k.
        for j in 1..k {
            if o_pieces[j] != n_pieces[j] {
                if !o_pieces[j].is_empty() {
                    if let Some(s_idx) = mid_segs[j - 1] {
                        let s_len = segments[s_idx].combined_text.len();
                        self.seg_edits.entry(s_idx).or_default().push((
                            0,
                            s_len,
                            n_pieces[j].to_string(),
                        ));
                    }
                } else if !n_pieces[j].is_empty() {
                    let offset = barriers[matched_barrier_indices[j - 1]].span.end;
                    let rpr = mid_segs[j - 1]
                        .and_then(|s| segments[s].baseline_rpr.clone())
                        .or_else(|| fallback_rpr.clone());
                    self.boundary_inserts
                        .entry(offset)
                        .or_default()
                        .push((n_pieces[j].to_string(), rpr));
                }
            }
        }

        // Piece k (trailing flank after B_{k-1}).
        if o_pieces[k] != n_pieces[k] {
            if !o_pieces[k].is_empty() {
                if let Some(s_idx) = right_seg {
                    self.seg_edits.entry(s_idx).or_default().push((
                        0,
                        right_end_in_seg,
                        n_pieces[k].to_string(),
                    ));
                }
            } else if !n_pieces[k].is_empty() {
                let offset = barriers[matched_barrier_indices[k - 1]].span.end;
                let rpr = right_seg
                    .and_then(|s| segments[s].baseline_rpr.clone())
                    .or_else(|| fallback_rpr.clone());
                self.boundary_inserts
                    .entry(offset)
                    .or_default()
                    .push((n_pieces[k].to_string(), rpr));
            }
        }

        self.match_count += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_barrier_aware_replace(
    doc_xml: &str,
    para_span: ByteSpan,
    incoming_cf: &[bool],
    clusters: &[EditableCluster],
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    include_sdt: bool,
    default_style: &RunStyle,
    mode: RichMode,
    word_diff: bool,
    preserve_vert_align: bool,
    mut track: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut Option<u64>,
    patches: &mut PatchSet,
    tracker: &mut VertAlignTracker,
) -> Result<usize, ReviewError> {
    let barriers =
        extract_protected_barriers_with_context(doc_xml, para_span, include_sdt, incoming_cf)?;
    if barriers.is_empty() {
        return Ok(0);
    }

    let segments = build_editable_segments(doc_xml, clusters);
    let items = interleave_segments_and_barriers(&segments, &barriers);
    let mut plan = BarrierReplacePlan::default();

    if contains_barrier_token(old_text) {
        // Mode A: explicit {{MATH}} / {{FIELD}} / {{BARRIER}} tokens.
        let old_pat = parse_barrier_pattern(old_text);
        let new_pat = parse_barrier_pattern(new_text);
        if old_pat.tokens != new_pat.tokens {
            let old_seq: Vec<&str> = old_pat.tokens.iter().map(|t| t.label()).collect();
            let new_seq: Vec<&str> = new_pat.tokens.iter().map(|t| t.label()).collect();
            return Err(ReviewError::Edit(format!(
                "barrier token sequence mismatch between old_text ({}) and new_text ({}); barriers cannot be dropped, added, or reordered",
                old_seq.join(", "),
                new_seq.join(", "),
            )));
        }

        let k = old_pat.tokens.len();
        let o_pieces: Vec<&str> = old_pat.pieces.iter().map(String::as_str).collect();
        let n_pieces: Vec<&str> = new_pat.pieces.iter().map(String::as_str).collect();
        let mut seg_cursors = vec![0usize; segments.len()];
        let mut next_item = 0usize;

        while next_item < items.len() {
            let mut matched_next: Option<usize> = None;
            for start_item in next_item..items.len() {
                let ParaItem::Barrier(b0_idx) = items[start_item] else {
                    continue;
                };
                if !old_pat.tokens[0].matches(barriers[b0_idx].kind) {
                    continue;
                }

                // Check leading flank O_0, skipping transparent revision/comment markers
                // (e.g., <w:del> left immediately before <m:oMath> by `math replace --track`).
                let (left_seg, left_start_in_seg) = if o_pieces[0].is_empty() {
                    (None, 0usize)
                } else {
                    let mut probe = start_item;
                    let left_seg_idx = loop {
                        let Some(prev) = probe.checked_sub(1) else {
                            break None;
                        };
                        match items[prev] {
                            ParaItem::Barrier(bi)
                                if is_transparent_adjacent_barrier(doc_xml, &barriers[bi]) =>
                            {
                                probe = prev;
                            }
                            ParaItem::Segment(ls) => break Some(ls),
                            _ => break None,
                        }
                    };
                    let Some(ls) = left_seg_idx else {
                        continue;
                    };
                    let seg_txt = &segments[ls].combined_text;
                    if !seg_txt.ends_with(o_pieces[0]) {
                        continue;
                    }
                    let start_off = seg_txt.len() - o_pieces[0].len();
                    if start_off < seg_cursors[ls] {
                        continue;
                    }
                    (Some(ls), start_off)
                };

                // Walk interior barriers 1..k and interior segments O_1..O_{k-1}.
                let mut cur_item = start_item;
                let mut barrier_indices = Vec::with_capacity(k);
                barrier_indices.push(b0_idx);
                let mut mid_segs = Vec::with_capacity(k.saturating_sub(1));
                let mut interior_ok = true;

                for j in 1..k {
                    let mut probe = cur_item + 1;
                    while let Some(&ParaItem::Barrier(bi)) = items.get(probe) {
                        if !old_pat.tokens[j].matches(barriers[bi].kind)
                            && is_transparent_adjacent_barrier(doc_xml, &barriers[bi])
                        {
                            probe += 1;
                        } else {
                            break;
                        }
                    }
                    let (mid_seg, next_b_item) = match items.get(probe) {
                        Some(ParaItem::Barrier(_)) => {
                            if !o_pieces[j].is_empty() {
                                interior_ok = false;
                                break;
                            }
                            (None, probe)
                        }
                        Some(ParaItem::Segment(ms_idx)) => {
                            if seg_cursors[*ms_idx] > 0
                                || segments[*ms_idx].combined_text != o_pieces[j]
                            {
                                interior_ok = false;
                                break;
                            }
                            let mut after_seg = probe + 1;
                            while let Some(&ParaItem::Barrier(bi)) = items.get(after_seg) {
                                if !old_pat.tokens[j].matches(barriers[bi].kind)
                                    && is_transparent_adjacent_barrier(doc_xml, &barriers[bi])
                                {
                                    after_seg += 1;
                                } else {
                                    break;
                                }
                            }
                            match items.get(after_seg) {
                                Some(ParaItem::Barrier(_)) => (Some(*ms_idx), after_seg),
                                _ => {
                                    interior_ok = false;
                                    break;
                                }
                            }
                        }
                        _ => {
                            interior_ok = false;
                            break;
                        }
                    };
                    let ParaItem::Barrier(bj_idx) = items[next_b_item] else {
                        interior_ok = false;
                        break;
                    };
                    if !old_pat.tokens[j].matches(barriers[bj_idx].kind) {
                        interior_ok = false;
                        break;
                    }
                    mid_segs.push(mid_seg);
                    barrier_indices.push(bj_idx);
                    cur_item = next_b_item;
                }
                if !interior_ok {
                    continue;
                }

                // Check trailing flank O_k.
                let (right_seg, right_end_in_seg, next_after_match) = if o_pieces[k].is_empty() {
                    (None, 0usize, cur_item + 1)
                } else {
                    let mut probe = cur_item + 1;
                    while let Some(&ParaItem::Barrier(bi)) = items.get(probe) {
                        if is_transparent_adjacent_barrier(doc_xml, &barriers[bi]) {
                            probe += 1;
                        } else {
                            break;
                        }
                    }
                    let Some(ParaItem::Segment(rs)) = items.get(probe) else {
                        continue;
                    };
                    let seg_txt = &segments[*rs].combined_text;
                    if !seg_txt.starts_with(o_pieces[k]) {
                        continue;
                    }
                    (Some(*rs), o_pieces[k].len(), probe + 1)
                };

                plan.record_match_pieces(
                    &segments,
                    &barriers,
                    left_seg,
                    left_start_in_seg,
                    &barrier_indices,
                    &mid_segs,
                    right_seg,
                    right_end_in_seg,
                    &o_pieces,
                    &n_pieces,
                );

                if let Some(rs) = right_seg {
                    seg_cursors[rs] = right_end_in_seg;
                }
                matched_next = Some(next_after_match);
                break;
            }
            let Some(next) = matched_next else {
                break;
            };
            next_item = next;
            if !replace_all {
                break;
            }
        }
    } else {
        // Mode B: visible-text anchor matching across Math & non-empty Field barriers.
        if contains_barrier_token(new_text) {
            return Err(ReviewError::Edit(
                "barrier placeholders ({{MATH}}/{{FIELD}}/{{BARRIER}}) in new_text require matching placeholders in old_text"
                    .to_string(),
            ));
        }

        // Partition items at OpaqueGap, non-transparent BarrierKind::Other, or empty-display Math/Field barriers.
        let groups = build_mode_b_groups(doc_xml, &items, &barriers);

        enum GroupSpan {
            Segment {
                seg_idx: usize,
                flat_start: usize,
                flat_end: usize,
            },
            Barrier {
                barrier_idx: usize,
                flat_start: usize,
                flat_end: usize,
            },
        }

        for group in &groups {
            let has_barrier = group.iter().any(|it| matches!(it, ParaItem::Barrier(_)));
            if !has_barrier {
                continue;
            }

            let mut flat_text = String::new();
            let mut g_spans: Vec<GroupSpan> = Vec::with_capacity(group.len());
            for item in group {
                match *item {
                    ParaItem::Segment(seg_idx) => {
                        let s = flat_text.len();
                        flat_text.push_str(&segments[seg_idx].combined_text);
                        let e = flat_text.len();
                        g_spans.push(GroupSpan::Segment {
                            seg_idx,
                            flat_start: s,
                            flat_end: e,
                        });
                    }
                    ParaItem::Barrier(barrier_idx) => {
                        let s = flat_text.len();
                        flat_text.push_str(&barriers[barrier_idx].visible_text);
                        let e = flat_text.len();
                        g_spans.push(GroupSpan::Barrier {
                            barrier_idx,
                            flat_start: s,
                            flat_end: e,
                        });
                    }
                    ParaItem::OpaqueGap => unreachable!(),
                }
            }

            let mut search_from = 0usize;
            while let Some(rel) = flat_text[search_from..].find(old_text) {
                let m_start = search_from + rel;
                let m_end = m_start + old_text.len();

                let mut touched_barriers: Vec<(usize, usize, usize, usize)> = Vec::new(); // (g_span_pos, barrier_idx, bs, be)
                for (g_pos, sp) in g_spans.iter().enumerate() {
                    if let GroupSpan::Barrier {
                        barrier_idx,
                        flat_start,
                        flat_end,
                    } = *sp
                        && flat_end > m_start
                        && flat_start < m_end
                    {
                        if m_start > flat_start || m_end < flat_end {
                            let kind_name = match barriers[barrier_idx].kind {
                                BarrierKind::Math => "math",
                                BarrierKind::Field => "field",
                                BarrierKind::Other => "barrier",
                            };
                            return Err(ReviewError::Edit(format!(
                                "cannot partially slice protected {kind_name} barrier '{}' when replacing '{old_text}'; include the full barrier or use {{{{MATH}}}}/{{{{FIELD}}}} placeholders",
                                barriers[barrier_idx].visible_text,
                            )));
                        }
                        touched_barriers.push((g_pos, barrier_idx, flat_start, flat_end));
                    }
                }

                if touched_barriers.is_empty() {
                    // Wholly inside one segment (defensive fallback).
                    if let Some(GroupSpan::Segment {
                        seg_idx,
                        flat_start,
                        ..
                    }) = g_spans.iter().find(|sp| match sp {
                        GroupSpan::Segment {
                            flat_start,
                            flat_end,
                            ..
                        } => *flat_end > m_start && *flat_start < m_end,
                        _ => false,
                    }) {
                        plan.seg_edits.entry(*seg_idx).or_default().push((
                            m_start - *flat_start,
                            m_end - *flat_start,
                            new_text.to_string(),
                        ));
                        plan.match_count += 1;
                    }
                } else {
                    let k = touched_barriers.len();
                    let mut o_pieces: Vec<&str> = Vec::with_capacity(k + 1);
                    let mut v_texts: Vec<(&str, BarrierKind)> = Vec::with_capacity(k);

                    o_pieces.push(&flat_text[m_start..touched_barriers[0].2]);
                    for j in 0..k {
                        let (_, b_idx, bs, be) = touched_barriers[j];
                        v_texts.push((&flat_text[bs..be], barriers[b_idx].kind));
                        if j + 1 < k {
                            o_pieces.push(&flat_text[be..touched_barriers[j + 1].2]);
                        }
                    }
                    o_pieces.push(&flat_text[touched_barriers[k - 1].3..m_end]);

                    let aligned = align_barriers_in_new_text(&o_pieces, &v_texts, new_text)?;
                    let mut n_pieces: Vec<&str> = Vec::with_capacity(k + 1);
                    n_pieces.push(&new_text[..aligned[0].0]);
                    for j in 1..k {
                        n_pieces.push(&new_text[aligned[j - 1].1..aligned[j].0]);
                    }
                    n_pieces.push(&new_text[aligned[k - 1].1..]);

                    let first_g_pos = touched_barriers[0].0;
                    let (left_seg, left_start_in_seg) = if o_pieces[0].is_empty() {
                        (None, 0usize)
                    } else {
                        let GroupSpan::Segment {
                            seg_idx,
                            flat_start,
                            ..
                        } = g_spans[first_g_pos - 1]
                        else {
                            unreachable!();
                        };
                        (Some(seg_idx), m_start - flat_start)
                    };

                    let mut mid_segs = Vec::with_capacity(k.saturating_sub(1));
                    for j in 1..k {
                        if o_pieces[j].is_empty() {
                            mid_segs.push(None);
                        } else {
                            let GroupSpan::Segment { seg_idx, .. } =
                                g_spans[touched_barriers[j - 1].0 + 1]
                            else {
                                unreachable!();
                            };
                            mid_segs.push(Some(seg_idx));
                        }
                    }

                    let last_g_pos = touched_barriers[k - 1].0;
                    let (right_seg, right_end_in_seg) = if o_pieces[k].is_empty() {
                        (None, 0usize)
                    } else {
                        let GroupSpan::Segment {
                            seg_idx,
                            flat_start,
                            ..
                        } = g_spans[last_g_pos + 1]
                        else {
                            unreachable!();
                        };
                        (Some(seg_idx), m_end - flat_start)
                    };

                    let b_indices: Vec<usize> = touched_barriers.iter().map(|t| t.1).collect();
                    plan.record_match_pieces(
                        &segments,
                        &barriers,
                        left_seg,
                        left_start_in_seg,
                        &b_indices,
                        &mid_segs,
                        right_seg,
                        right_end_in_seg,
                        &o_pieces,
                        &n_pieces,
                    );
                }

                search_from = m_end;
                if !replace_all {
                    break;
                }
            }
            if !replace_all && plan.match_count > 0 {
                break;
            }
        }
    }

    if plan.match_count == 0 {
        return Ok(0);
    }

    // Emit merged non-overlapping segment edits.
    let para_xml = para_span.slice(doc_xml);
    for (seg_idx, mut edits) in plan.seg_edits {
        edits.sort_by_key(|(s, e, _)| (*s, *e));
        apply_segment_replacements(
            doc_xml,
            para_xml,
            &segments[seg_idx],
            &edits,
            default_style,
            mode,
            word_diff,
            preserve_vert_align,
            track.as_deref_mut(),
            fallback_next_id,
            patches,
            tracker,
        )?;
    }

    // Emit merged boundary insertions (at most one PatchOp per unique byte offset).
    let mut merged_boundary_inserts: BTreeMap<usize, String> = BTreeMap::new();
    for (offset, insertions) in plan.boundary_inserts {
        let mut compiled = String::new();
        for (txt, rpr) in insertions {
            compiled.push_str(&compile_inline_with_rpr(
                &txt,
                rpr.as_deref(),
                default_style,
                mode,
                track.as_deref_mut(),
            )?);
        }
        if !compiled.is_empty() {
            let needs_ins_escape = compiled.contains("<w:ins") || compiled.contains("<m:oMath");
            let (norm_offset, final_xml) = if needs_ins_escape {
                match find_enclosing_ins_at_offset(doc_xml, para_span, offset)? {
                    Some(EnclosingInsPlacement::AtStart(ins_start)) => (ins_start, compiled),
                    Some(EnclosingInsPlacement::AtEnd(ins_end)) => (ins_end, compiled),
                    Some(EnclosingInsPlacement::Interior(outer_ins_open)) => {
                        let new_id = crate::track::alloc_rev_id_or_seed(
                            track.as_deref_mut(),
                            fallback_next_id,
                            doc_xml,
                            para_xml,
                        );
                        let reopened =
                            crate::track::reopen_ins_tag_with_id(&outer_ins_open, new_id);
                        (offset, format!("</w:ins>{compiled}{reopened}"))
                    }
                    None => (offset, compiled),
                }
            } else {
                (offset, compiled)
            };
            merged_boundary_inserts
                .entry(norm_offset)
                .or_default()
                .push_str(&final_xml);
        }
    }
    for (norm_offset, xml) in merged_boundary_inserts {
        patches.insert_at(norm_offset, xml);
    }

    Ok(plan.match_count)
}

#[allow(clippy::too_many_arguments)]
fn emit_flat_slice<'a>(
    slice_runs: &[(
        &'a EditableRun,
        Option<&'a wordx_span::InsWrapperInfo>,
        usize,
        usize,
    )],
    out: &mut String,
    open_ins: &mut Option<&'a wordx_span::InsWrapperInfo>,
    s: usize,
    e: usize,
    mut tb: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut Option<u64>,
    doc_xml: &str,
    para_xml: &str,
) {
    if s >= e {
        return;
    }
    for &(r, r_ins, rs, re) in slice_runs {
        if re <= s || rs >= e {
            continue;
        }
        let ss = s.saturating_sub(rs);
        let se = e.min(re) - rs;
        if ss >= se {
            continue;
        }
        if open_ins.map(|x| x.ins_span) != r_ins.map(|x| x.ins_span) {
            if open_ins.is_some() {
                out.push_str("</w:ins>");
            }
            if let Some(new_i) = r_ins {
                let new_id = crate::track::alloc_rev_id_or_seed(
                    tb.as_deref_mut(),
                    fallback_next_id,
                    doc_xml,
                    para_xml,
                );
                out.push_str(&crate::track::reopen_ins_tag_with_id(
                    &new_i.open_tag,
                    new_id,
                ));
            }
            *open_ins = r_ins;
        }
        out.push_str(&build_run_with_rpr(
            r.rpr_xml.as_deref(),
            &r.text[ss..se],
            false,
        ));
    }
}

/// Returns `true` when `raw` looks like a heading paragraph style ID
/// (`Heading1`..`Heading9`, `heading 1`..`heading 9`, `"1"`..`"9"`, `"标题 1"`..`"标题 9"`, etc.).
fn is_heading_style_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.len() == 1 && matches!(trimmed.as_bytes()[0], b'1'..=b'9') {
        return true;
    }
    crate::stats::infer_heading_level_from_name(trimmed).is_some()
}

fn should_strip_heading_ppr_child(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match e.name().as_ref() {
        "w:keepNext" | "w:outlineLvl" => true,
        "w:pStyle" => e
            .attributes()
            .flatten()
            .any(|a| a.key.as_ref() == "w:val" && is_heading_style_id(a.value.as_ref())),
        _ => false,
    }
}

/// Strips heading layout flags (`<w:keepNext>` and `<w:outlineLvl>`) and heading
/// `<w:pStyle>` declarations from a cloned `<w:pPr>...</w:pPr>` fragment, collapsing
/// an empty `<w:pPr></w:pPr>` or `<w:pPr/>` to an empty string when no other paragraph
/// properties remain. Body styles (e.g. `BodyText`, `Normal`) are preserved.
pub(crate) fn strip_heading_layout_props(ppr_xml: &str) -> String {
    strip_xml_children_by(ppr_xml, "w:pPr", should_strip_heading_ppr_child, true)
        .unwrap_or_default()
}

fn should_strip_inserted_ppr_child(e: &quick_xml::events::BytesStart<'_>) -> bool {
    matches!(e.name().as_ref(), "w:tabs" | "w:sectPr" | "w:pPrChange")
        || should_strip_heading_ppr_child(e)
}

/// Strips heading layout flags, heading `<w:pStyle>` declarations, equation/layout
/// `<w:tabs>` stops, `<w:sectPr>`, and `<w:pPrChange>` from a cloned `<w:pPr>...</w:pPr>`
/// fragment when inserting a sibling paragraph, collapsing an empty `<w:pPr></w:pPr>` or
/// `<w:pPr/>` to an empty string.
pub(crate) fn strip_inserted_para_layout_props(ppr_xml: &str) -> String {
    strip_xml_children_by(ppr_xml, "w:pPr", should_strip_inserted_ppr_child, true)
        .unwrap_or_default()
}

/// Appends paragraph insertion patches into `patches` and advances `next_rev_id`
/// without immediately applying `patches` to `doc_xml`.
///
/// Returns `(report, needs_math_ns, insert_offset)`.
#[allow(clippy::too_many_arguments)]
pub fn edit_insert_paragraph_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    before: bool,
    text: &str,
    opts: &EditOptions,
    patches: &mut PatchSet,
    next_rev_id: &mut u64,
) -> Result<(EditReport, bool, usize), ReviewError> {
    let para = resolve_paragraph(index, selector)?;
    let tpl = wordx_span::style::extract_cloned_para_style_template(para.span.slice(doc_xml));
    let base_ppr = if opts.preserve_heading_props {
        tpl.p_pr_xml
    } else {
        strip_inserted_para_layout_props(&tpl.p_pr_xml)
    };
    let date_iso = opts.resolved_date();

    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::from_next_id(
            &opts.author,
            &date_iso,
            *next_rev_id,
        ))
    } else {
        None
    };

    let ppr_xml = if let Some(tb_ref) = tb.as_mut() {
        let p_rev_id = tb_ref.alloc_id();
        inject_ppr_revision_marker(&base_ppr, "ins", p_rev_id, &opts.author, &date_iso)
    } else {
        base_ppr
    };

    let body_xml = compile_inline_xml(text, &tpl.run_style, opts.mode, tb.as_mut())?;
    let new_para_xml = format!("<w:p>{ppr_xml}{body_xml}</w:p>");
    let needs_omml_ns = new_para_xml.contains("<m:");

    let offset = if before {
        para.span.start
    } else {
        para.span.end
    };
    patches.insert_at(offset, new_para_xml);
    if let Some(tb_ref) = tb {
        *next_rev_id = tb_ref.next_id();
    }

    Ok((
        EditReport {
            action: if before {
                "insert_before".to_string()
            } else {
                "insert_after".to_string()
            },
            para_idx: para.index,
            replacements: 1,
            track_changes: opts.track_changes,
        },
        needs_omml_ns,
        offset,
    ))
}

/// Inserts a new styled paragraph before or after the selected anchor paragraph.
pub fn edit_insert_paragraph(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    before: bool,
    text: &str,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let mut patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let (rep, needs_omml_ns, _offset) = edit_insert_paragraph_into_patches(
        doc_xml,
        index,
        selector,
        before,
        text,
        opts,
        &mut patches,
        &mut next_rev_id,
    )?;
    let updated = patches.apply(doc_xml)?;
    let updated = if needs_omml_ns {
        wordx_span::ensure_part_xmlns(&updated, "xmlns:m", wordx_span::OMML_NS_URI)
            .map_err(|e| ReviewError::Xml(e.to_string()))?
    } else {
        updated
    };

    Ok((updated, rep))
}

#[derive(Default)]
struct PprScanInfo {
    has_live_sect_pr: bool,
    has_top_rpr: bool,
    first_tail_pos: Option<usize>,
}

fn inspect_ppr_structure(ppr_xml: &str) -> PprScanInfo {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut info = PprScanInfo::default();
    if ppr_xml.trim().is_empty() {
        return info;
    }
    let mut reader = Reader::from_str(ppr_xml);
    reader.config_mut().trim_text(false);
    let mut elem_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut change_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if elem_depth == 0 {
                    elem_depth = 1;
                    continue;
                }
                if change_depth > 0 {
                    if qn.as_ref() == "w:pPrChange" {
                        change_depth += 1;
                    }
                    elem_depth += 1;
                    continue;
                }
                if elem_depth == 1 {
                    match qn.as_ref() {
                        "w:sectPr" => {
                            info.has_live_sect_pr = true;
                            info.first_tail_pos.get_or_insert(ev_start);
                        }
                        "w:pPrChange" => {
                            info.first_tail_pos.get_or_insert(ev_start);
                            change_depth += 1;
                        }
                        "w:rPr" => info.has_top_rpr = true,
                        _ => {}
                    }
                }
                elem_depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || change_depth > 0 || elem_depth != 1 {
                    continue;
                }
                match qn.as_ref() {
                    "w:sectPr" => {
                        info.has_live_sect_pr = true;
                        info.first_tail_pos.get_or_insert(ev_start);
                    }
                    "w:pPrChange" => {
                        info.first_tail_pos.get_or_insert(ev_start);
                    }
                    "w:rPr" => info.has_top_rpr = true,
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" && fallback_depth > 0 {
                    fallback_depth -= 1;
                    continue;
                }
                if fallback_depth > 0 || elem_depth == 0 {
                    continue;
                }
                elem_depth -= 1;
                if change_depth > 0 && qn.as_ref() == "w:pPrChange" {
                    change_depth -= 1;
                }
            }
            _ => {}
        }
    }
    info
}

fn ensure_sole_cell_para_not_deleted(
    doc_xml: &str,
    index: &DocumentIndex,
    para: &ParagraphSpan,
) -> Result<(), ReviewError> {
    if !para.in_table {
        return Ok(());
    }
    let Some(table_idx) = para.table_idx else {
        return Ok(());
    };
    let Some(tbl) = index.tables.get(table_idx) else {
        return Ok(());
    };
    let rows = wordx_span::parse_table_structure(doc_xml, tbl.span)?;
    let cell = para
        .row_idx
        .and_then(|ri| rows.get(ri))
        .and_then(|r| para.col_idx.and_then(|ci| r.cells.get(ci)))
        .filter(|c| c.paragraph_spans.contains(&para.span))
        .or_else(|| {
            rows.iter()
                .flat_map(|r| r.cells.iter())
                .find(|c| c.paragraph_spans.contains(&para.span))
        });
    if let Some(c) = cell {
        if c.paragraph_spans.len() <= 1 {
            return Err(ReviewError::Edit(format!(
                "refusing to delete p{} because it is the sole paragraph inside its table cell (use table set-cell to clear cell content, or --track to mark deletion)",
                para.index
            )));
        }
        if let Some(last_nested) = c.nested_table_spans.last()
            && para.span.start >= last_nested.end
        {
            let trailing_count = c
                .paragraph_spans
                .iter()
                .filter(|ps| ps.start >= last_nested.end)
                .count();
            if trailing_count <= 1 {
                return Err(ReviewError::Edit(format!(
                    "refusing to delete p{} because it is the sole trailing paragraph after a nested table inside its table cell (use --track to mark deletion)",
                    para.index
                )));
            }
        }
    }
    Ok(())
}

fn find_top_level_ins_spans_in_para(
    doc_xml: &str,
    para_span: ByteSpan,
) -> Result<Vec<(ByteSpan, String)>, ReviewError> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let slice = para_span.slice(doc_xml);
    if !slice.contains("<w:ins") {
        return Ok(Vec::new());
    }

    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut barrier_depth = 0usize;
    let mut ins_stack: Vec<(usize, String)> = Vec::new();
    let mut out = Vec::new();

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
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:p" {
                    p_depth += 1;
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qname == "w:pPr" && barrier_depth == 0 {
                    ppr_depth += 1;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if matches!(
                    qname,
                    "w:sdt"
                        | "w:hyperlink"
                        | "w:del"
                        | "w:moveFrom"
                        | "w:moveTo"
                        | "w:smartTag"
                        | "w:customXml"
                        | "w:fldSimple"
                ) {
                    barrier_depth += 1;
                    continue;
                }
                if barrier_depth == 0 && qname == "w:ins" {
                    ins_stack.push((
                        para_span.start + ev_start,
                        slice[ev_start..ev_end].to_string(),
                    ));
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || p_depth != 1 || ppr_depth > 0 || barrier_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:ins" {
                    out.push((
                        ByteSpan {
                            start: para_span.start + ev_start,
                            end: para_span.start + ev_end,
                        },
                        slice[ev_start..ev_end].to_string(),
                    ));
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:p" {
                    p_depth = p_depth.saturating_sub(1);
                    if p_depth == 0 {
                        break;
                    }
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qname == "w:pPr" && ppr_depth > 0 {
                    ppr_depth -= 1;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if matches!(
                    qname,
                    "w:sdt"
                        | "w:hyperlink"
                        | "w:del"
                        | "w:moveFrom"
                        | "w:moveTo"
                        | "w:smartTag"
                        | "w:customXml"
                        | "w:fldSimple"
                ) {
                    barrier_depth = barrier_depth.saturating_sub(1);
                    continue;
                }
                if barrier_depth == 0
                    && qname == "w:ins"
                    && let Some((ins_start, open_tag)) = ins_stack.pop()
                    && ins_stack.is_empty()
                {
                    out.push((
                        ByteSpan {
                            start: ins_start,
                            end: para_span.start + ev_end,
                        },
                        open_tag,
                    ));
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

fn patch_deleted_para_ins_wrapper(
    doc_xml: &str,
    ins_span: ByteSpan,
    ins_open_tag: &str,
    ins_clusters: &[&EditableCluster],
    ins_maths: &[&wordx_span::MathSpan],
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
) -> Result<(), ReviewError> {
    if ins_open_tag.trim_end().ends_with("/>")
        || ins_span.len() < ins_open_tag.len() + "</w:ins>".len()
    {
        patches.delete(ins_span);
        return Ok(());
    }
    let ins_inner_start = ins_span.start + ins_open_tag.len();
    let ins_inner_end = ins_span.end - "</w:ins>".len();

    let mut actions: Vec<(usize, usize, String)> =
        Vec::with_capacity(ins_clusters.len() + ins_maths.len());
    for cluster in ins_clusters {
        let (Some(first), Some(last)) = (cluster.runs.first(), cluster.runs.last()) else {
            continue;
        };
        let mut del_runs = String::new();
        for r in &cluster.runs {
            del_runs.push_str(&build_run_with_rpr(r.rpr_xml.as_deref(), &r.text, true));
        }
        let del_xml = tb.wrap_deletion(&del_runs)?;
        actions.push((first.run_span.start, last.run_span.end, del_xml));
    }
    for m in ins_maths {
        actions.push((m.span.start, m.span.end, String::new()));
    }
    actions.sort_by_key(|(s, e, _)| (*s, *e));

    let mut rebuilt = String::new();
    let mut cursor = ins_inner_start;
    let mut ins_open = false;
    let mut used_orig_id = false;

    for (act_s, act_e, repl) in actions {
        if act_s < cursor {
            continue;
        }
        let kept = &doc_xml[cursor..act_s];
        if !kept.trim().is_empty() {
            if !ins_open {
                if !used_orig_id {
                    rebuilt.push_str(ins_open_tag);
                    used_orig_id = true;
                } else {
                    rebuilt.push_str(&crate::track::reopen_ins_tag_with_id(
                        ins_open_tag,
                        tb.alloc_id(),
                    ));
                }
                ins_open = true;
            }
            rebuilt.push_str(kept);
        }
        if !repl.is_empty() {
            if ins_open {
                rebuilt.push_str("</w:ins>");
                ins_open = false;
            }
            rebuilt.push_str(&repl);
        }
        cursor = act_e;
    }

    let tail = &doc_xml[cursor..ins_inner_end];
    if !tail.trim().is_empty() {
        if !ins_open {
            if !used_orig_id {
                rebuilt.push_str(ins_open_tag);
            } else {
                rebuilt.push_str(&crate::track::reopen_ins_tag_with_id(
                    ins_open_tag,
                    tb.alloc_id(),
                ));
            }
            ins_open = true;
        }
        rebuilt.push_str(tail);
    }
    if ins_open {
        rebuilt.push_str("</w:ins>");
    }

    if rebuilt.is_empty() {
        patches.delete(ins_span);
    } else {
        patches.replace(ins_span, rebuilt);
    }
    Ok(())
}

/// Appends paragraph deletion patches into `patches` and advances `next_rev_id`
/// without immediately applying `patches` to `doc_xml`.
///
/// Preserves citation-delete protection, sole-cell-paragraph protection, and live
/// `<w:pPr><w:sectPr>` protection.
pub fn edit_delete_paragraph_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    opts: &EditOptions,
    patches: &mut PatchSet,
    next_rev_id: &mut u64,
) -> Result<EditReport, ReviewError> {
    let para = resolve_paragraph(index, selector)?;

    if !opts.allow_citation_delete {
        let cites = detect_citations(doc_xml, index);
        if cites.iter().any(|c| c.para_idx == Some(para.index)) {
            return Err(ReviewError::Edit(format!(
                "refusing to delete p{} because it contains managed citation fields (pass --allow-citation-delete to override)",
                para.index
            )));
        }
    }

    let para_slice = para.span.slice(doc_xml);
    let p_open_end = para.span.start + para_slice.find('>').map(|i| i + 1).unwrap_or(5);

    if !opts.track_changes {
        ensure_sole_cell_para_not_deleted(doc_xml, index, para)?;
        if let Some(ppr_end) = para.p_pr_end
            && inspect_ppr_structure(&doc_xml[p_open_end..ppr_end]).has_live_sect_pr
        {
            return Err(ReviewError::Edit(format!(
                "refusing to delete p{} because its <w:pPr> carries a live <w:sectPr> section break (use --track or edit its text instead)",
                para.index
            )));
        }
        patches.delete(para.span);
        return Ok(EditReport {
            action: "delete_para".to_string(),
            para_idx: para.index,
            replacements: 1,
            track_changes: false,
        });
    }

    let date_iso = opts.resolved_date();
    let mut tb = TrackChangeBuilder::from_next_id(&opts.author, &date_iso, *next_rev_id);
    let p_del_id = tb.alloc_id();
    let mut local_patches = PatchSet::new();

    if let Some(ppr_end) = para.p_pr_end {
        let cleaned_ppr = wordx_span::style::strip_ppr_ins_del(&doc_xml[p_open_end..ppr_end]);
        let info = inspect_ppr_structure(&cleaned_ppr);
        let staged_ppr = if !info.has_top_rpr
            && let Some(tail_pos) = info.first_tail_pos
        {
            format!(
                "{}<w:rPr></w:rPr>{}",
                &cleaned_ppr[..tail_pos],
                &cleaned_ppr[tail_pos..]
            )
        } else if info.has_top_rpr
            && let Some(tail_pos) = info.first_tail_pos
        {
            let head = cleaned_ppr[..tail_pos].replacen("<w:rPr/>", "<w:rPr></w:rPr>", 1);
            format!("{head}{}", &cleaned_ppr[tail_pos..])
        } else {
            cleaned_ppr
        };
        let new_ppr =
            inject_ppr_revision_marker(&staged_ppr, "del", p_del_id, &opts.author, &date_iso);
        local_patches.replace(
            ByteSpan {
                start: p_open_end,
                end: ppr_end,
            },
            new_ppr,
        );
    } else if let Some(stripped) = para_slice.strip_suffix("/>") {
        let new_ppr = inject_ppr_revision_marker("", "del", p_del_id, &opts.author, &date_iso);
        local_patches.replace(
            para.span,
            format!("{}>{new_ppr}</w:p>", stripped.trim_end()),
        );
        patches.extend(local_patches);
        *next_rev_id = tb.next_id();
        return Ok(EditReport {
            action: "delete_para".to_string(),
            para_idx: para.index,
            replacements: 1,
            track_changes: true,
        });
    } else {
        let new_ppr = inject_ppr_revision_marker("", "del", p_del_id, &opts.author, &date_iso);
        local_patches.insert_at(p_open_end, new_ppr);
    }

    let ins_spans = find_top_level_ins_spans_in_para(doc_xml, para.span)?;
    let clusters = extract_editable_clusters_with_context(
        doc_xml,
        para.span,
        false,
        index.incoming_complex_fields(para.span.start),
    )?;

    // Remove bare math outside revision wrappers so no orphan <m:oMath> remains.
    for m in &index.math_spans {
        if m.para_idx == Some(para.index) && !m.wrapped_in_revision {
            local_patches.delete(m.span);
        }
    }

    for (ins_span, ins_open_tag) in &ins_spans {
        let ins_clusters: Vec<&EditableCluster> = clusters
            .iter()
            .filter(|c| {
                c.ins_wrapper
                    .as_ref()
                    .is_some_and(|w| w.ins_span == *ins_span)
            })
            .collect();
        let ins_maths: Vec<&wordx_span::MathSpan> = index
            .math_spans
            .iter()
            .filter(|m| {
                m.para_idx == Some(para.index)
                    && m.span.start >= ins_span.start
                    && m.span.end <= ins_span.end
            })
            .collect();
        patch_deleted_para_ins_wrapper(
            doc_xml,
            *ins_span,
            ins_open_tag,
            &ins_clusters,
            &ins_maths,
            &mut local_patches,
            &mut tb,
        )?;
    }

    for cluster in &clusters {
        let handled_by_ins = cluster
            .ins_wrapper
            .as_ref()
            .is_some_and(|w| ins_spans.iter().any(|(sp, _)| *sp == w.ins_span));
        if !handled_by_ins {
            crate::track::patch_cluster_deletion(cluster, &mut local_patches, &mut tb)?;
        }
    }

    patches.extend(local_patches);
    *next_rev_id = tb.next_id();
    Ok(EditReport {
        action: "delete_para".to_string(),
        para_idx: para.index,
        replacements: 1,
        track_changes: true,
    })
}

/// Deletes a paragraph (or marks all its runs and paragraph break as `<w:del>` when tracked).
///
/// Guards against corrupting OOXML structure:
/// - Refuses to delete paragraphs containing Zotero/EndNote citations unless `allow_citation_delete` is set.
/// - Without `--track`, refuses to delete the sole `<w:p>` inside a `<w:tc>` table cell (ECMA-376 §17.4.66).
/// - Without `--track`, refuses to delete a paragraph carrying a live `<w:pPr><w:sectPr>` section break.
/// - With `--track`, expands self-closing `<w:p .../>` into `<w:p ...><w:pPr>...</w:pPr></w:p>` and preserves live `<w:sectPr>`/`<w:pPrChange>`.
pub fn edit_delete_paragraph(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let mut patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let rep = edit_delete_paragraph_into_patches(
        doc_xml,
        index,
        selector,
        opts,
        &mut patches,
        &mut next_rev_id,
    )?;
    let updated = patches.apply(doc_xml)?;
    Ok((updated, rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_para_by_w14_para_id_and_bookmark_name() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
            r#"<w:p w14:paraId="AA11BB22"><w:r><w:t>First</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="CC33DD44"><w:bookmarkStart w:id="1" w:name="TargetSec"/><w:r><w:t>Second</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let sel_id = ParaSelector::from_args(Some("id:aa11bb22"), None).unwrap();
        assert_eq!(resolve_paragraph(&idx, &sel_id).unwrap().index, 0);
        let sel_bm = ParaSelector::from_args(Some("bm:TargetSec"), None).unwrap();
        assert_eq!(resolve_paragraph(&idx, &sel_bm).unwrap().index, 1);
    }

    #[test]
    fn cross_format_and_prooferr_replace_preserves_unaffected_runs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Adaptive </w:t></w:r>"#,
            r#"<w:proofErr w:type="spellStart"/>"#,
            r#"<w:r><w:rPr><w:b/><w:bCs/></w:rPr><w:t>solver</w:t></w:r>"#,
            r#"<w:proofErr w:type="spellEnd"/>"#,
            r#"<w:r><w:t xml:space="preserve"> converges steadily.</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Adaptive solver",
            "Newton **method**",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(
            updated.contains(r#"<w:r><w:t xml:space="preserve"> converges steadily.</w:t></w:r>"#)
        );
        assert!(updated.contains("<w:b/><w:bCs/>"));
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(
            idx2.paragraphs[0].final_text,
            "Newton method converges steadily."
        );
    }

    #[test]
    fn cross_cluster_replace_across_ins_and_replace_all_preserve_rpr() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Adaptive </w:t></w:r>"#,
            r#"<w:ins w:id="5" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:rPr><w:b/></w:rPr><w:t>solver</w:t></w:r></w:ins>"#,
            r#"<w:r><w:t xml:space="preserve"> converges.</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            author: "B".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Adaptive solver",
            "Linear scheme",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "Linear scheme converges.");

        // Also check replace_all=true across runs with distinct rPr.
        let doc_multi = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>foo </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>mid </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>foo end</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx_m = DocumentIndex::parse(doc_multi).unwrap();
        let (u_m, rep_m) = edit_replace_text(
            doc_multi,
            &idx_m,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts,
        )
        .unwrap();
        assert_eq!(rep_m.replacements, 2);
        assert!(
            u_m.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">mid </w:t></w:r>"#)
        );
        assert_eq!(
            DocumentIndex::parse(&u_m).unwrap().paragraphs[0].final_text,
            "bar mid bar end"
        );
    }

    #[test]
    fn textbox_paragraph_resolve_replace_and_insert_skip_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>"#,
            r#"<w:p><w:r><w:t>Body intro</w:t></w:r></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><w:txbxContent>"#,
            r#"<w:p w14:paraId="BB112233"><w:r><w:t>Box alpha text</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:txbxContent>"#,
            r#"<w:p><w:r><w:t>Box alpha text</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></w:pict></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let tb_para = resolve_paragraph(&idx, &ParaSelector::Anchor("Box alpha".into())).unwrap();
        assert!(tb_para.in_textbox);
        assert_eq!(tb_para.para_id.as_deref(), Some("BB112233"));

        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u1, _) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::ParaId("BB112233".into()),
            "alpha",
            "beta",
            false,
            &opts,
        )
        .unwrap();
        let idx1 = DocumentIndex::parse(&u1).unwrap();
        assert_eq!(idx1.paragraphs[tb_para.index].final_text, "Box beta text");
        // Fallback branch remains completely untouched.
        assert!(u1.contains("<mc:Fallback><w:pict><w:txbxContent><w:p><w:r><w:t>Box alpha text</w:t></w:r></w:p></w:txbxContent></w:pict></mc:Fallback>"));

        let (u2, _) = edit_insert_paragraph(
            &u1,
            &idx1,
            &ParaSelector::Index(tb_para.index),
            false,
            "Second box line",
            &opts,
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&u2).unwrap();
        assert_eq!(idx2.paragraphs.len(), 4);
        assert!(idx2.paragraphs[3].in_textbox);
        assert_eq!(idx2.paragraphs[3].final_text, "Second box line");
    }

    #[test]
    fn include_sdt_replace_edits_inline_sdt_preserving_sdt_pr() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Name: </w:t></w:r>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="AuthorName"/></w:sdtPr><w:sdtContent><w:r><w:t>Old Name</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        assert!(
            edit_replace_text(
                doc,
                &idx,
                &ParaSelector::Index(0),
                "Old Name",
                "New Name",
                false,
                &opts
            )
            .is_err()
        );

        let (updated, rep) = edit_replace_text_with_opts(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Old Name",
            "New Name",
            false,
            true,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(updated.contains(r#"<w:sdtPr><w:tag w:val="AuthorName"/></w:sdtPr>"#));
        assert!(updated.contains("New Name"));
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "Name: New Name");
    }

    #[test]
    fn word_diff_replace_emits_minimal_tracked_ops_preserving_whitespace_and_rpr() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t>Here we analyze weak trends</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // Word-level minimal diff (default word_diff: true, works in both Plain and plain Markup).
        let opts_wd = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Here we analyze weak trends",
            "Here we quantify weak trends",
            false,
            &opts_wd,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        assert!(updated.contains(&format!(
            r#"<w:r>{rpr}<w:t xml:space="preserve">Here we </w:t></w:r>"#
        )));
        assert!(updated.contains(&format!(
            r#"<w:r>{rpr}<w:delText>analyze</w:delText></w:r></w:del>"#
        )));
        assert!(updated.contains(&format!(r#"<w:r>{rpr}<w:t>quantify</w:t></w:r></w:ins>"#)));
        assert!(updated.contains(&format!(
            r#"<w:r>{rpr}<w:t xml:space="preserve"> weak trends</w:t></w:r>"#
        )));
        assert!(!updated.contains("<w:delText>Here we analyze weak trends</w:delText>"));
        assert!(updated.contains("<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"));

        let idx_wd = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(
            idx_wd.paragraphs[0].original_text,
            "Here we analyze weak trends"
        );
        assert_eq!(
            idx_wd.paragraphs[0].final_text,
            "Here we quantify weak trends"
        );
        assert_eq!(idx_wd.math_spans.len(), 1);
        assert!(!idx_wd.math_spans[0].wrapped_in_revision);

        let (accepted, _) = crate::accept::accept_all_revisions(&updated, &idx_wd).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[0].final_text,
            "Here we quantify weak trends"
        );
        let (rejected, _) = crate::accept::reject_revisions(
            &updated,
            &idx_wd,
            &crate::accept::RevisionFilter::default(),
            true,
        )
        .unwrap();
        assert_eq!(
            DocumentIndex::parse(&rejected).unwrap().paragraphs[0].final_text,
            "Here we analyze weak trends"
        );

        // Fallback when word_diff == false emits whole-span <w:del> + <w:ins>.
        let opts_whole = EditOptions {
            word_diff: false,
            ..opts_wd
        };
        let (whole_doc, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Here we analyze weak trends",
            "Here we quantify weak trends",
            false,
            &opts_whole,
        )
        .unwrap();
        assert!(whole_doc.contains("<w:delText>Here we analyze weak trends</w:delText>"));
        assert!(whole_doc.contains("<w:t>Here we quantify weak trends</w:t>"));
    }

    #[test]
    fn rich_word_diff_preserves_unchanged_words_subscript_and_flushes_omath_outside_ins() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t>We report old metric trends during 2010–2015 across runs.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let new_rich = r"We report *p* < 0.01 metric ($\alpha_{k}$) trends for CO~2~ during 2020–2025 across runs.";
        let (updated, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "We report old metric trends during 2010–2015 across runs.",
            new_rich,
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        // Unchanged prefix/middle/suffix remain outside <w:del> and <w:ins>.
        assert!(updated.contains(r#"<w:t xml:space="preserve">We report </w:t></w:r><w:del "#));
        assert!(updated.contains(r#"<w:t xml:space="preserve"> across runs.</w:t></w:r>"#));
        assert!(!updated.contains("<w:delText>We report old metric trends"));
        // Rich formatting inside <w:ins>: italic *p* and subscript CO~2~.
        assert!(updated.contains("<w:i/><w:iCs/>"));
        assert!(updated.contains(r#"<w:vertAlign w:val="subscript"/>"#));
        // En-dash token is reused outside revisions between minimal numeric replacements.
        assert!(updated.contains("<w:t>2020</w:t>"));
        assert!(updated.contains("<w:t>\u{2013}</w:t>"));
        assert!(updated.contains("<w:t>2025</w:t>"));

        // <m:oMath> must sit directly under <w:p> outside <w:ins>.
        let parsed = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(parsed.math_spans.len(), 1);
        assert!(!parsed.math_spans[0].wrapped_in_revision);

        let (accepted, _) = crate::accept::accept_all_revisions(&updated, &parsed).unwrap();
        let acc_text = DocumentIndex::parse(&accepted).unwrap().paragraphs[0]
            .final_text
            .clone();
        assert!(acc_text.contains("We report p < 0.01 metric ("));
        assert!(acc_text.contains(") trends for CO2 during 2020\u{2013}2025 across runs."));

        // --no-word-diff fallback emits full-span deletion + rich insertion (still flushing OMML outside <w:ins>).
        let opts_whole = EditOptions {
            word_diff: false,
            ..opts
        };
        let (whole_doc, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "We report old metric trends during 2010–2015 across runs.",
            new_rich,
            false,
            &opts_whole,
        )
        .unwrap();
        assert!(whole_doc.contains(
            "<w:delText>We report old metric trends during 2010\u{2013}2015 across runs.</w:delText>"
        ));
        let whole_idx = DocumentIndex::parse(&whole_doc).unwrap();
        assert_eq!(whole_idx.math_spans.len(), 1);
        assert!(!whole_idx.math_spans[0].wrapped_in_revision);
    }

    #[test]
    fn cjk_word_diff_reuses_unchanged_characters_outside_revisions() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr>"#;
        let old_zh = "实验样本处理流程在高温条件下表现稳定";
        let new_zh = "高温条件下实验样本处理流程显著优化稳定";
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t>{old_zh}</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
            old_zh = old_zh,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            ..EditOptions::default()
        };

        let (updated, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            old_zh,
            new_zh,
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        // Unchanged CJK runs stay directly in untracked <w:r><w:t>...</w:t></w:r> preserving rPr.
        assert!(updated.contains(&format!("<w:r>{rpr}<w:t>实验样本处理流程</w:t></w:r>")));
        assert!(updated.contains(&format!("<w:r>{rpr}<w:t>稳定</w:t></w:r>")));
        assert!(!updated.contains(&format!("<w:delText>{old_zh}</w:delText>")));

        let parsed = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(parsed.paragraphs[0].original_text, old_zh);
        assert_eq!(parsed.paragraphs[0].final_text, new_zh);

        let (accepted, _) = crate::accept::accept_all_revisions(&updated, &parsed).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[0].final_text,
            new_zh
        );
        let (rejected, _) = crate::accept::reject_revisions(
            &updated,
            &parsed,
            &crate::accept::RevisionFilter::default(),
            true,
        )
        .unwrap();
        assert_eq!(
            DocumentIndex::parse(&rejected).unwrap().paragraphs[0].final_text,
            old_zh
        );
    }

    #[test]
    fn edit_replace_text_preserves_comment_range_markers_and_refuses_straddling() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Alpha </w:t></w:r>"#,
            r#"<w:commentRangeStart w:id="7"/>"#,
            r#"<w:r><w:t>target phrase</w:t></w:r>"#,
            r#"<w:commentRangeEnd w:id="7"/>"#,
            r#"<w:r><w:commentReference w:id="7"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> omega.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            ..EditOptions::default()
        };

        // Replacing strictly inside the commented cluster preserves commentRangeStart/End/Reference verbatim.
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "target phrase",
            "updated phrase",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(updated.contains(r#"<w:commentRangeStart w:id="7"/>"#));
        assert!(updated.contains(r#"<w:commentRangeEnd w:id="7"/>"#));
        assert!(updated.contains(r#"<w:commentReference w:id="7"/>"#));

        // Straddling across <w:commentRangeStart/> must be refused cleanly rather than wiping comment markers.
        let err = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Alpha target",
            "Beta target",
            false,
            &opts,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("protected")
                || msg.contains("barrier")
                || msg.contains("boundary")
                || msg.contains("not found")
                || msg.contains("span"),
            "unexpected straddle error: {msg}"
        );
    }

    #[test]
    fn plain_and_markup_replace_preserve_run_rpr_untracked_and_tracked() {
        let base_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let italic_rpr = r#"<w:rPr><w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:i/><w:iCs/><w:color w:val="1F4E79"/><w:sz w:val="22"/><w:szCs w:val="22"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve">Published in </w:t></w:r>"#,
                r#"<w:r>{italic_rpr}<w:t>Journal of Examples</w:t></w:r>"#,
                r#"<w:r><w:t>.</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            italic_rpr = italic_rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // 1. Untracked RichMode::Plain preserves verbatim <w:rPr>.
        let opts_plain_untracked = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-02T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_plain, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_plain_untracked,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(u_plain.contains(&format!("<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_plain).unwrap().paragraphs[0].final_text,
            "Published in New Journal."
        );

        // 2. Tracked RichMode::Plain with word_diff = false preserves verbatim <w:rPr> on both <w:del> and <w:ins>.
        let opts_plain_tracked_whole = EditOptions {
            track_changes: true,
            word_diff: false,
            ..opts_plain_untracked.clone()
        };
        let (u_whole, rep_w) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_plain_tracked_whole,
        )
        .unwrap();
        assert_eq!(rep_w.replacements, 1);
        assert!(u_whole.contains(&format!(
            "<w:r>{italic_rpr}<w:delText>Journal of Examples</w:delText></w:r></w:del>"
        )));
        assert!(u_whole.contains(&format!(
            "<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r></w:ins>"
        )));
        let idx_whole = DocumentIndex::parse(&u_whole).unwrap();
        assert_eq!(
            idx_whole.paragraphs[0].original_text,
            "Published in Journal of Examples."
        );
        assert_eq!(
            idx_whole.paragraphs[0].final_text,
            "Published in New Journal."
        );

        // 3. Tracked RichMode::Plain with word_diff = true preserves verbatim <w:rPr>.
        let opts_plain_tracked_wd = EditOptions {
            track_changes: true,
            word_diff: true,
            ..opts_plain_untracked.clone()
        };
        let (u_wd, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_plain_tracked_wd,
        )
        .unwrap();
        assert!(u_wd.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve">New </w:t></w:r></w:ins>"#
        )));
        assert!(u_wd.contains(&format!("<w:r>{italic_rpr}<w:t>Journal</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_wd).unwrap().paragraphs[0].final_text,
            "Published in New Journal."
        );

        // 4. RichMode::Markup preserves base <w:rPr> on plain segments and applies explicit inline markdown.
        let opts_markup_untracked = EditOptions {
            track_changes: false,
            mode: RichMode::Markup,
            ..opts_plain_untracked
        };
        let (u_markup_plain, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_markup_untracked,
        )
        .unwrap();
        assert!(u_markup_plain.contains(&format!("<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r>")));

        let (u_markup_styled, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New **Bold** Journal",
            false,
            &opts_markup_untracked,
        )
        .unwrap();
        assert!(u_markup_styled.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve">New </w:t></w:r>"#
        )));
        assert!(u_markup_styled.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve"> Journal</w:t></w:r>"#
        )));
        assert!(u_markup_styled.contains("<w:b/><w:bCs/>"));
        assert!(u_markup_styled.contains(r#"<w:color w:val="1F4E79"/>"#));
        assert!(u_markup_styled.contains(r#"<w:sz w:val="22"/>"#));
        assert!(u_markup_styled.contains("<w:t>Bold</w:t>"));
        assert_eq!(
            DocumentIndex::parse(&u_markup_styled).unwrap().paragraphs[0].final_text,
            "Published in New Bold Journal."
        );
    }

    #[test]
    fn replace_all_preserves_distinct_rpr_across_formatted_and_cross_cluster_runs() {
        let italic_rpr = r#"<w:rPr><w:i/><w:iCs/><w:sz w:val="22"/></w:rPr>"#;
        let bold_rpr = r#"<w:rPr><w:b/><w:bCs/><w:color w:val="0055AA"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">Example one, </w:t></w:r>"#,
                r#"<w:r>{bold_rpr}<w:t xml:space="preserve">Example two, </w:t></w:r>"#,
                r#"<w:r><w:t>Example three.</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            italic_rpr = italic_rpr,
            bold_rpr = bold_rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // Untracked replace_all in RichMode::Plain preserves each run's distinct rPr (including None).
        let opts_untracked = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-02T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_untracked, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Example",
            "Sample",
            true,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep.replacements, 3);
        assert!(u_untracked.contains(&format!("<w:r>{italic_rpr}<w:t>Sample</w:t></w:r>")));
        assert!(u_untracked.contains(&format!("<w:r>{bold_rpr}<w:t>Sample</w:t></w:r>")));
        assert!(u_untracked.contains("<w:r><w:t>Sample</w:t></w:r>"));
        assert_eq!(
            DocumentIndex::parse(&u_untracked).unwrap().paragraphs[0].final_text,
            "Sample one, Sample two, Sample three."
        );

        // Tracked replace_all with both word_diff=false and word_diff=true preserves each run's rPr.
        for wd in [false, true] {
            let opts_tracked = EditOptions {
                track_changes: true,
                word_diff: wd,
                ..opts_untracked.clone()
            };
            let (u_tracked, rep_t) = edit_replace_text(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                "Example",
                "Sample",
                true,
                &opts_tracked,
            )
            .unwrap();
            assert_eq!(rep_t.replacements, 3);
            assert!(
                u_tracked.contains(&format!("<w:r>{italic_rpr}<w:t>Sample</w:t></w:r></w:ins>"))
            );
            assert!(u_tracked.contains(&format!("<w:r>{bold_rpr}<w:t>Sample</w:t></w:r></w:ins>")));
            assert!(u_tracked.contains("<w:r><w:t>Sample</w:t></w:r></w:ins>"));
            let idx_t = DocumentIndex::parse(&u_tracked).unwrap();
            let (acc, _) = crate::accept::accept_all_revisions(&u_tracked, &idx_t).unwrap();
            assert_eq!(
                DocumentIndex::parse(&acc).unwrap().paragraphs[0].final_text,
                "Sample one, Sample two, Sample three."
            );
            let (rej, _) = crate::accept::reject_revisions(
                &u_tracked,
                &idx_t,
                &crate::accept::RevisionFilter::default(),
                true,
            )
            .unwrap();
            assert_eq!(
                DocumentIndex::parse(&rej).unwrap().paragraphs[0].final_text,
                "Example one, Example two, Example three."
            );
        }

        // Cross-cluster replace_all across <w:ins> boundaries preserves each match's starting run rPr.
        let doc_cross = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">Old </w:t></w:r>"#,
                r#"<w:ins w:id="1" w:author="AuthorA" w:date="2026-11-01T00:00:00Z"><w:r>{italic_rpr}<w:t>Title</w:t></w:r></w:ins>"#,
                r#"<w:r><w:t xml:space="preserve"> and </w:t></w:r>"#,
                r#"<w:r>{bold_rpr}<w:t xml:space="preserve">Old </w:t></w:r>"#,
                r#"<w:ins w:id="2" w:author="AuthorA" w:date="2026-11-01T00:00:00Z"><w:r>{bold_rpr}<w:t>Title</w:t></w:r></w:ins>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            italic_rpr = italic_rpr,
            bold_rpr = bold_rpr,
        );
        let idx_c = DocumentIndex::parse(&doc_cross).unwrap();
        let (u_cross, rep_c) = edit_replace_text(
            &doc_cross,
            &idx_c,
            &ParaSelector::Index(0),
            "Old Title",
            "New Title",
            true,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep_c.replacements, 2);
        assert!(u_cross.contains(&format!("<w:r>{italic_rpr}<w:t>New Title</w:t></w:r>")));
        assert!(u_cross.contains(&format!("<w:r>{bold_rpr}<w:t>New Title</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_cross).unwrap().paragraphs[0].final_text,
            "New Title and New Title"
        );

        let opts_cross_tracked = EditOptions {
            track_changes: true,
            word_diff: false,
            ..opts_untracked
        };
        let (u_cross_t, rep_ct) = edit_replace_text(
            &doc_cross,
            &idx_c,
            &ParaSelector::Index(0),
            "Old Title",
            "New Title",
            true,
            &opts_cross_tracked,
        )
        .unwrap();
        assert_eq!(rep_ct.replacements, 2);
        assert!(u_cross_t.contains(&format!(
            "<w:r>{italic_rpr}<w:t>New Title</w:t></w:r></w:ins>"
        )));
        assert!(u_cross_t.contains(&format!(
            "<w:r>{bold_rpr}<w:t>New Title</w:t></w:r></w:ins>"
        )));
        assert_eq!(
            DocumentIndex::parse(&u_cross_t).unwrap().paragraphs[0].final_text,
            "New Title and New Title"
        );
    }

    #[test]
    fn replace_inside_existing_ins_cluster_preserves_rpr_and_plain_after_styled() {
        let lead_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let italic_rpr = r#"<w:rPr><w:i/><w:iCs/><w:sz w:val="22"/></w:rPr>"#;
        let bold_rpr = r#"<w:rPr><w:b/><w:bCs/><w:color w:val="0055AA"/></w:rPr>"#;

        // 1. Single-match replacement inside an existing <w:ins> (untracked and tracked).
        let doc_single = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{lead_rpr}<w:t xml:space="preserve">Lead </w:t></w:r>"#,
                r#"<w:ins w:id="5" w:author="AuthorA" w:date="2026-11-01T00:00:00Z">"#,
                r#"<w:r>{italic_rpr}<w:t>prefix Journal of Examples suffix</w:t></w:r>"#,
                r#"</w:ins>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            lead_rpr = lead_rpr,
            italic_rpr = italic_rpr,
        );
        let idx_s = DocumentIndex::parse(&doc_single).unwrap();

        let opts_untracked = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-02T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_s_plain, rep_sp) = edit_replace_text(
            &doc_single,
            &idx_s,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep_sp.replacements, 1);
        assert!(u_s_plain.contains(&format!("<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_s_plain).unwrap().paragraphs[0].final_text,
            "Lead prefix New Journal suffix"
        );

        let opts_tracked = EditOptions {
            track_changes: true,
            ..opts_untracked.clone()
        };
        let (u_s_tracked, rep_st) = edit_replace_text(
            &doc_single,
            &idx_s,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_st.replacements, 1);
        assert!(u_s_tracked.contains(&format!(
            "<w:r>{italic_rpr}<w:delText>Journal of Examples</w:delText></w:r></w:del>"
        )));
        assert!(u_s_tracked.contains(&format!(
            "<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r></w:ins>"
        )));
        let idx_st = DocumentIndex::parse(&u_s_tracked).unwrap();
        assert_eq!(
            idx_st.paragraphs[0].final_text,
            "Lead prefix New Journal suffix"
        );

        // 2. Multi-match replace_all inside an existing <w:ins> with prefix, suffix, and mixed rPr.
        let doc_multi_ins = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
                r#"<w:r>{lead_rpr}<w:t xml:space="preserve">Lead </w:t></w:r>"#,
                r#"<w:ins w:id="5" w:author="AuthorA" w:date="2026-11-01T00:00:00Z">"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">pre foo mid </w:t></w:r>"#,
                r#"<w:r>{bold_rpr}<w:t>foo post</w:t></w:r>"#,
                r#"</w:ins>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            lead_rpr = lead_rpr,
            italic_rpr = italic_rpr,
            bold_rpr = bold_rpr,
        );
        let idx_mi = DocumentIndex::parse(&doc_multi_ins).unwrap();

        let (u_mi_tracked, rep_mit) = edit_replace_text(
            &doc_multi_ins,
            &idx_mi,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_mit.replacements, 2);
        assert!(u_mi_tracked.contains(&format!("<w:r>{italic_rpr}<w:t>bar</w:t></w:r></w:ins>")));
        assert!(u_mi_tracked.contains(&format!("<w:r>{bold_rpr}<w:t>bar</w:t></w:r></w:ins>")));
        let idx_mit = DocumentIndex::parse(&u_mi_tracked).unwrap();
        assert_eq!(
            idx_mit.paragraphs[0].final_text,
            "Lead pre bar mid bar post"
        );
        let (acc_mi, _) = crate::accept::accept_all_revisions(&u_mi_tracked, &idx_mit).unwrap();
        assert_eq!(
            DocumentIndex::parse(&acc_mi).unwrap().paragraphs[0].final_text,
            "Lead pre bar mid bar post"
        );

        let (u_mi_untracked, rep_miu) = edit_replace_text(
            &doc_multi_ins,
            &idx_mi,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep_miu.replacements, 2);
        assert!(u_mi_untracked.contains(&format!("<w:r>{italic_rpr}<w:t>bar</w:t></w:r>")));
        assert!(u_mi_untracked.contains(&format!("<w:r>{bold_rpr}<w:t>bar</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_mi_untracked).unwrap().paragraphs[0].final_text,
            "Lead pre bar mid bar post"
        );

        // Untracked multi-match with math inside <w:ins> splits <w:ins> so <m:oMath> stays outside.
        let opts_markup_untracked = EditOptions {
            mode: RichMode::Markup,
            ..opts_untracked
        };
        let (u_mi_math, rep_mim) = edit_replace_text(
            &doc_multi_ins,
            &idx_mi,
            &ParaSelector::Index(0),
            "foo",
            "val $x$",
            true,
            &opts_markup_untracked,
        )
        .unwrap();
        assert_eq!(rep_mim.replacements, 2);
        assert!(u_mi_math.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve">val </w:t></w:r>"#
        )));
        assert!(u_mi_math.contains(&format!(
            r#"<w:r>{bold_rpr}<w:t xml:space="preserve">val </w:t></w:r>"#
        )));
        let idx_mim = DocumentIndex::parse(&u_mi_math).unwrap();
        assert_eq!(idx_mim.math_spans.len(), 2);
        assert!(idx_mim.math_spans.iter().all(|m| !m.wrapped_in_revision));

        // 3. Word-diff replacement across italic run followed by plain run must not leak italic onto plain run.
        let doc_mixed = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">Journal </w:t></w:r>"#,
                r#"<w:r><w:t>old</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            italic_rpr = italic_rpr,
        );
        let idx_mix = DocumentIndex::parse(&doc_mixed).unwrap();
        let (u_mix, _) = edit_replace_text(
            &doc_mixed,
            &idx_mix,
            &ParaSelector::Index(0),
            "Journal old",
            "Journal new",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert!(u_mix.contains("<w:r><w:t>new</w:t></w:r></w:ins>"));
        assert!(!u_mix.contains(&format!("<w:r>{italic_rpr}<w:t>new</w:t></w:r>")));
    }

    #[test]
    fn insert_paragraph_strips_heading_layout_props_by_default_and_respects_preserve_flag() {
        assert!(!EditOptions::default().preserve_heading_props);

        // 1. Heading with pStyle + keepNext + outlineLvl + spacing/ind/jc.
        let heading_ppr = concat!(
            r#"<w:pPr>"#,
            r#"<w:pStyle w:val="Heading1"/>"#,
            r#"<w:keepNext/>"#,
            r#"<w:spacing w:before="240" w:after="120"/>"#,
            r#"<w:ind w:firstLine="480"/>"#,
            r#"<w:jc w:val="left"/>"#,
            r#"<w:outlineLvl w:val="1"/>"#,
            r#"</w:pPr>"#,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p>{heading_ppr}<w:r><w:t>Section One</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            heading_ppr = heading_ppr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // Default (preserve_heading_props = false, untracked): strips heading pStyle,
        // keepNext & outlineLvl, keeps spacing/ind/jc and leaves anchor heading untouched.
        let opts_default = EditOptions::default();
        let (u_default, rep_def) = edit_insert_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Body paragraph.",
            &opts_default,
        )
        .unwrap();
        assert_eq!(rep_def.action, "insert_after");
        wordx_span::verify_well_formed_xml(&u_default).unwrap();
        let idx_def = DocumentIndex::parse(&u_default).unwrap();
        assert_eq!(idx_def.paragraphs.len(), 2);
        assert_eq!(idx_def.paragraphs[1].final_text, "Body paragraph.");
        let anchor_xml = idx_def.paragraphs[0].span.slice(&u_default);
        let inserted_xml = idx_def.paragraphs[1].span.slice(&u_default);
        assert!(anchor_xml.contains(r#"<w:pStyle w:val="Heading1"/>"#));
        assert!(anchor_xml.contains("<w:keepNext/>"));
        assert!(anchor_xml.contains(r#"<w:outlineLvl w:val="1"/>"#));
        assert!(!inserted_xml.contains("w:keepNext"));
        assert!(!inserted_xml.contains("w:outlineLvl"));
        assert!(!inserted_xml.contains("w:pStyle"));
        assert!(idx_def.paragraphs[1].style.is_none());
        assert!(inserted_xml.contains(r#"<w:spacing w:before="240" w:after="120"/>"#));
        assert!(inserted_xml.contains(r#"<w:ind w:firstLine="480"/>"#));
        assert!(inserted_xml.contains(r#"<w:jc w:val="left"/>"#));

        // Tracked mode (preserve_heading_props = false, track_changes = true): strips heading
        // props & heading pStyle cleanly before injecting <w:rPr><w:ins .../></w:rPr>.
        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-03T00:00:00Z".to_string()),
            ..EditOptions::default()
        };
        let (u_tracked, _) = edit_insert_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Tracked body paragraph.",
            &opts_tracked,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_tracked).unwrap();
        let idx_tr = DocumentIndex::parse(&u_tracked).unwrap();
        assert_eq!(idx_tr.paragraphs.len(), 2);
        assert_eq!(idx_tr.paragraphs[1].final_text, "Tracked body paragraph.");
        let inserted_tr = idx_tr.paragraphs[1].span.slice(&u_tracked);
        assert!(!inserted_tr.contains("w:keepNext"));
        assert!(!inserted_tr.contains("w:outlineLvl"));
        assert!(!inserted_tr.contains("w:pStyle"));
        assert!(idx_tr.paragraphs[1].style.is_none());
        assert!(inserted_tr.contains("<w:rPr><w:ins "));
        let (accepted, _) = crate::accept::accept_all_revisions(&u_tracked, &idx_tr).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[1].final_text,
            "Tracked body paragraph."
        );

        // Opt-in preserve_heading_props = true retains <w:pStyle>, <w:keepNext/>, and <w:outlineLvl/>.
        let opts_preserve = EditOptions {
            preserve_heading_props: true,
            ..EditOptions::default()
        };
        let (u_keep, _) = edit_insert_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Subheading",
            &opts_preserve,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_keep).unwrap();
        let idx_keep = DocumentIndex::parse(&u_keep).unwrap();
        let inserted_keep = idx_keep.paragraphs[1].span.slice(&u_keep);
        assert!(inserted_keep.contains(r#"<w:pStyle w:val="Heading1"/>"#));
        assert!(inserted_keep.contains("<w:keepNext/>"));
        assert!(inserted_keep.contains(r#"<w:outlineLvl w:val="1"/>"#));
    }

    #[test]
    fn insert_paragraph_collapses_empty_ppr_after_stripping_heading_props_including_open_close() {
        // Heading whose <w:pPr> has only open/close heading layout flags.
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:keepNext w:val="1"></w:keepNext><w:outlineLvl w:val="1"></w:outlineLvl></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let (u_untracked, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Plain body.",
            &EditOptions::default(),
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_untracked).unwrap();
        let idx_u = DocumentIndex::parse(&u_untracked).unwrap();
        let ins_u = idx_u.paragraphs[1].span.slice(&u_untracked);
        assert!(!ins_u.contains("<w:pPr"));
        assert!(!ins_u.contains("w:keepNext"));
        assert!(!ins_u.contains("w:outlineLvl"));
        assert!(ins_u.starts_with("<w:p><w:r>"));

        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-03T00:00:00Z".to_string()),
            ..EditOptions::default()
        };
        let (u_tracked, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Tracked plain body.",
            &opts_tracked,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_tracked).unwrap();
        let idx_t = DocumentIndex::parse(&u_tracked).unwrap();
        let ins_t = idx_t.paragraphs[1].span.slice(&u_tracked);
        assert!(!ins_t.contains("w:keepNext"));
        assert!(!ins_t.contains("w:outlineLvl"));
        assert!(ins_t.starts_with("<w:p><w:pPr><w:rPr><w:ins "));

        // Direct checks on strip_heading_layout_props edge cases.
        assert_eq!(strip_heading_layout_props(""), "");
        assert_eq!(strip_heading_layout_props("<w:pPr/>"), "");
        assert_eq!(strip_heading_layout_props("<w:pPr></w:pPr>"), "");
        let spaced_ppr = r#"<w:pPr> <w:keepNext/> <w:outlineLvl w:val="1"/> </w:pPr>"#;
        assert_eq!(strip_heading_layout_props(spaced_ppr), "");
        let body_ppr = r#"<w:pPr><w:pStyle w:val="BodyText"/><w:ind w:firstLine="420"/></w:pPr>"#;
        assert_eq!(strip_heading_layout_props(body_ppr), body_ppr);
        let normal_ppr = r#"<w:pPr><w:pStyle w:val="Normal"/></w:pPr>"#;
        assert_eq!(strip_heading_layout_props(normal_ppr), normal_ppr);
    }

    #[test]
    fn insert_paragraph_after_heading_styles_clears_heading_level_by_default() {
        let styles_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let style_levels = crate::stats::parse_styles_heading_levels(styles_xml);
        let heading_level_of = |para_xml: &str, style: Option<&str>| -> Option<u8> {
            crate::stats::extract_inline_outline_lvl(para_xml).or_else(|| {
                style.and_then(|st| {
                    style_levels
                        .get(st)
                        .copied()
                        .or_else(|| crate::stats::infer_heading_level_from_name(st))
                })
            })
        };

        for style_id in ["1", "Heading1", "heading 2", "标题 1"] {
            let doc = format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="{style_id}"/></w:pPr><w:r><w:t>Heading Anchor</w:t></w:r></w:p>"#,
                    r#"</w:body></w:document>"#,
                ),
                style_id = style_id,
            );
            let idx = DocumentIndex::parse(&doc).unwrap();
            assert!(
                heading_level_of(
                    idx.paragraphs[0].span.slice(&doc),
                    idx.paragraphs[0].style.as_deref()
                )
                .is_some(),
                "expected anchor {style_id} to resolve as a heading"
            );

            let (u_default, _) = edit_insert_paragraph(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                false,
                "Body paragraph after heading.",
                &EditOptions::default(),
            )
            .unwrap();
            wordx_span::verify_well_formed_xml(&u_default).unwrap();
            let idx_def = DocumentIndex::parse(&u_default).unwrap();
            let ins_def = &idx_def.paragraphs[1];
            assert!(
                ins_def.style.is_none(),
                "expected default insert after {style_id} to clear style, got {:?}",
                ins_def.style
            );
            assert_eq!(
                heading_level_of(ins_def.span.slice(&u_default), ins_def.style.as_deref()),
                None,
                "expected default insert after {style_id} to clear heading_level"
            );

            let (u_preserve, _) = edit_insert_paragraph(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                false,
                "Sibling heading.",
                &EditOptions {
                    preserve_heading_props: true,
                    ..EditOptions::default()
                },
            )
            .unwrap();
            wordx_span::verify_well_formed_xml(&u_preserve).unwrap();
            let idx_keep = DocumentIndex::parse(&u_preserve).unwrap();
            let ins_keep = &idx_keep.paragraphs[1];
            assert_eq!(ins_keep.style.as_deref(), Some(style_id));
            assert!(
                heading_level_of(ins_keep.span.slice(&u_preserve), ins_keep.style.as_deref())
                    .is_some(),
                "expected preserve_heading_props=true after {style_id} to keep heading_level"
            );
        }
    }

    #[test]
    fn prevents_rpr_bleed_and_matches_style_tagged_word_diff() {
        let base_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr>"#;
        let sup_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/><w:vertAlign w:val="superscript"/></w:rPr>"#;
        let bold_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:b/><w:bCs/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr>"#;

        let opts_markup_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-05T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        // 1. Superscript ^2^ and bold **Key** must not bleed onto adjacent inserted plain runs,
        //    and post-math Plain runs must re-resolve against right-boundary/baseline.
        let doc_sup = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve">Threshold </w:t></w:r>"#,
                r#"<w:r>{sup_rpr}<w:t>2</w:t></w:r>"#,
                r#"<w:r>{base_rpr}<w:t>. applies here</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            sup_rpr = sup_rpr,
        );
        let idx_sup = DocumentIndex::parse(&doc_sup).unwrap();
        let (u_sup, _) = edit_replace_text(
            &doc_sup,
            &idx_sup,
            &ParaSelector::Index(0),
            "Threshold 2. applies here",
            "Threshold ^2^now $x$ post. applies here",
            false,
            &opts_markup_tracked,
        )
        .unwrap();
        assert!(!u_sup.contains("<w:delText>2</w:delText>"));
        assert!(u_sup.contains(&format!(
            r#"<w:r>{base_rpr}<w:t xml:space="preserve">now </w:t></w:r></w:ins>"#
        )));
        assert!(u_sup.contains(&format!(
            r#"<w:r>{base_rpr}<w:t xml:space="preserve"> post</w:t></w:r></w:ins>"#
        )));
        assert!(u_sup.contains("<m:oMath>"));
        assert!(!u_sup.contains("superscript\"/></w:rPr><w:t xml:space=\"preserve\">now"));
        assert!(!u_sup.contains("superscript\"/></w:rPr><w:t xml:space=\"preserve\"> post"));
        let idx_u_sup = DocumentIndex::parse(&u_sup).unwrap();
        assert_eq!(
            idx_u_sup.paragraphs[0].final_text,
            "Threshold 2now  post. applies here"
        );

        let doc_bold = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{bold_rpr}<w:t>Key</w:t></w:r>"#,
                r#"<w:r>{base_rpr}<w:t>: old</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            bold_rpr = bold_rpr,
        );
        let idx_bold = DocumentIndex::parse(&doc_bold).unwrap();
        let (u_bold, _) = edit_replace_text(
            &doc_bold,
            &idx_bold,
            &ParaSelector::Index(0),
            "Key: old",
            "**Key**: updated",
            false,
            &opts_markup_tracked,
        )
        .unwrap();
        assert!(!u_bold.contains("<w:delText>Key</w:delText>"));
        assert!(u_bold.contains(&format!("<w:r>{base_rpr}<w:t>updated</w:t></w:r></w:ins>")));
        assert!(!u_bold.contains(&format!("<w:r>{bold_rpr}<w:t>updated</w:t></w:r>")));

        // 2. Mixed-run whole replacement (word_diff = false & untracked) starting on superscript
        //    uses clean baseline rather than bleeding superscript across the whole replacement.
        let doc_mixed_sup = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{sup_rpr}<w:t>2</w:t></w:r>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve"> tail text</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            sup_rpr = sup_rpr,
        );
        let idx_ms = DocumentIndex::parse(&doc_mixed_sup).unwrap();
        let (u_ms, _) = edit_replace_text(
            &doc_mixed_sup,
            &idx_ms,
            &ParaSelector::Index(0),
            "2 tail",
            "plain head",
            false,
            &EditOptions {
                word_diff: false,
                ..opts_markup_tracked.clone()
            },
        )
        .unwrap();
        assert!(u_ms.contains(&format!(
            "<w:r>{base_rpr}<w:t>plain head</w:t></w:r></w:ins>"
        )));
        assert!(!u_ms.contains(&format!("<w:r>{sup_rpr}<w:t>plain head</w:t></w:r>")));

        // 3. Style-tagged word diff: unchanged ^−2^ produces zero <w:del>/<w:ins>,
        //    and plain "2" never matches superscript "2".
        let doc_scale = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve">Scale </w:t></w:r>"#,
                r#"<w:r>{sup_rpr}<w:t>−2</w:t></w:r>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve"> with 2.5 units</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            sup_rpr = sup_rpr,
        );
        let idx_sc = DocumentIndex::parse(&doc_scale).unwrap();
        let (u_sc, _) = edit_replace_text(
            &doc_scale,
            &idx_sc,
            &ParaSelector::Index(0),
            "Scale −2 with 2.5 units",
            "Scale ^−2^ with 2.6 units",
            false,
            &opts_markup_tracked,
        )
        .unwrap();
        assert!(!u_sc.contains("<w:delText>−"));
        assert!(!u_sc.contains("<w:delText>2"));
        assert!(u_sc.contains(&format!(
            "<w:r>{base_rpr}<w:delText>5</w:delText></w:r></w:del>"
        )));
        assert!(u_sc.contains(&format!("<w:r>{base_rpr}<w:t>6</w:t></w:r></w:ins>")));

        // Replacing superscript "2" with plain "2" in Markup mode emits <w:del> + <w:ins>.
        let doc_plain_vs_sup = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve">Value </w:t></w:r>"#,
                r#"<w:r>{sup_rpr}<w:t>2</w:t></w:r>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve"> end</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            sup_rpr = sup_rpr,
        );
        let idx_pvs = DocumentIndex::parse(&doc_plain_vs_sup).unwrap();
        let (u_pvs, _) = edit_replace_text(
            &doc_plain_vs_sup,
            &idx_pvs,
            &ParaSelector::Index(0),
            "Value 2 end",
            "Value 2 end",
            false,
            &opts_markup_tracked,
        )
        .unwrap();
        assert!(u_pvs.contains(&format!(
            "<w:r>{sup_rpr}<w:delText>2</w:delText></w:r></w:del>"
        )));
        assert!(u_pvs.contains(&format!("<w:r>{base_rpr}<w:t>2</w:t></w:r></w:ins>")));
    }

    #[test]
    fn replace_text_and_insert_paragraph_inject_xmlns_m_when_omml_emitted() {
        let scaffold = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Alpha formula here.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(scaffold).unwrap();
        let opts_markup = EditOptions {
            mode: RichMode::Markup,
            ..EditOptions::default()
        };

        let (u_rep, _) = edit_replace_text(
            scaffold,
            &idx,
            &ParaSelector::Index(0),
            "formula",
            "$x^2$",
            false,
            &opts_markup,
        )
        .unwrap();
        assert!(u_rep.contains(&format!(r#"xmlns:m="{}""#, wordx_span::OMML_NS_URI)));
        wordx_span::verify_well_formed_xml(&u_rep).unwrap();
        assert_eq!(DocumentIndex::parse(&u_rep).unwrap().math_spans.len(), 1);

        let (u_ins, _) = edit_insert_paragraph(
            scaffold,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Eq: $$a + b$$",
            &opts_markup,
        )
        .unwrap();
        assert!(u_ins.contains(&format!(r#"xmlns:m="{}""#, wordx_span::OMML_NS_URI)));
        wordx_span::verify_well_formed_xml(&u_ins).unwrap();
        assert_eq!(DocumentIndex::parse(&u_ins).unwrap().math_spans.len(), 1);
    }

    #[test]
    fn barrier_aware_replace_across_omath_and_zotero_field_plain_tracked_and_word_diff() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let math_xml =
            r#"<m:oMath><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>ψ</m:t></m:r></m:oMath>"#;
        let zot_xml = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Smith, 2020)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t xml:space="preserve">The parameter </w:t></w:r>{math_xml}<w:r>{rpr}<w:t xml:space="preserve"> controls prior work </w:t></w:r>{zot_xml}<w:r>{rpr}<w:t xml:space="preserve"> cleanly.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
            math_xml = math_xml,
            zot_xml = zot_xml,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // 1. Mode B (visible-text anchor matching) across <m:oMath> with track=false.
        let opts_plain = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-05T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_plain, rep_p) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "The parameter ψ controls",
            "The dimensionless parameter ψ governs",
            false,
            &opts_plain,
        )
        .unwrap();
        assert_eq!(rep_p.replacements, 1);
        assert!(u_plain.contains(math_xml));
        assert!(u_plain.contains(zot_xml));
        let idx_p = DocumentIndex::parse(&u_plain).unwrap();
        assert_eq!(
            idx_p.paragraphs[0].final_text,
            "The dimensionless parameter  governs prior work (Smith, 2020) cleanly."
        );
        assert!(
            crate::lint::lint_document(&u_plain, &idx_p, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| i.code != "W007")
        );

        // 2. Mode B across both <m:oMath> AND complex Zotero citation field with track=true, word_diff=true.
        let opts_tracked_wd = EditOptions {
            track_changes: true,
            word_diff: true,
            mode: RichMode::Markup,
            ..opts_plain.clone()
        };
        let (u_wd, rep_wd) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "The parameter ψ controls prior work (Smith, 2020) cleanly.",
            "The **key** parameter ψ governs earlier studies (Smith, 2020) accurately.",
            false,
            &opts_tracked_wd,
        )
        .unwrap();
        assert_eq!(rep_wd.replacements, 1);
        assert!(u_wd.contains(math_xml));
        assert!(u_wd.contains(zot_xml));
        let idx_wd = DocumentIndex::parse(&u_wd).unwrap();
        assert_eq!(idx_wd.math_spans.len(), 1);
        assert!(!idx_wd.math_spans[0].wrapped_in_revision);
        assert_eq!(idx_wd.fields.len(), 1);
        assert!(!idx_wd.fields[0].in_revision);
        assert!(u_wd.contains("<w:b/><w:bCs/>"));
        assert!(
            crate::lint::lint_document(&u_wd, &idx_wd, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| i.code != "W007")
        );

        let (accepted, _) = crate::accept::accept_all_revisions(&u_wd, &idx_wd).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[0].final_text,
            "The key parameter  governs earlier studies (Smith, 2020) accurately."
        );
        let (rejected, _) = crate::accept::reject_revisions(
            &u_wd,
            &idx_wd,
            &crate::accept::RevisionFilter::default(),
            true,
        )
        .unwrap();
        assert_eq!(
            DocumentIndex::parse(&rejected).unwrap().paragraphs[0].final_text,
            "The parameter  controls prior work (Smith, 2020) cleanly."
        );

        // 3. Mode B with track=true, word_diff=false.
        let opts_tracked_whole = EditOptions {
            track_changes: true,
            word_diff: false,
            ..opts_plain
        };
        let (u_whole, rep_w) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "prior work (Smith, 2020) cleanly.",
            "recent studies (Smith, 2020) robustly.",
            false,
            &opts_tracked_whole,
        )
        .unwrap();
        assert_eq!(rep_w.replacements, 1);
        assert!(u_whole.contains(zot_xml));
        let idx_w = DocumentIndex::parse(&u_whole).unwrap();
        assert!(!idx_w.fields[0].in_revision);
        assert!(
            crate::lint::lint_document(&u_whole, &idx_w, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| i.code != "W007")
        );
    }

    #[test]
    fn explicit_placeholders_empty_flanks_replace_all_and_safety_guards() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let math_a = r#"<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"#;
        let math_b = r#"<m:oMath><m:r><m:t>y</m:t></m:r></m:oMath>"#;
        let sdt_cite = r#"<w:sdt><w:sdtPr><w:tag w:val="ZOTERO_CITATION"/></w:sdtPr><w:sdtContent><w:r><w:t>(Doe, 2022)</w:t></w:r></w:sdtContent></w:sdt>"#;

        // 1. Empty-prefix insertion before leading <m:oMath> and multi-barrier {{MATH}} + {{FIELD}}.
        let doc_lead = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p>{math_a}<w:r>{rpr}<w:t xml:space="preserve"> is positive per </w:t></w:r>{sdt_cite}<w:r>{rpr}<w:t>.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
            math_a = math_a,
            sdt_cite = sdt_cite,
        );
        let idx_lead = DocumentIndex::parse(&doc_lead).unwrap();
        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Editor".to_string(),
            date_iso: Some("2026-12-05T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        let (u_lead, rep_l) = edit_replace_text(
            &doc_lead,
            &idx_lead,
            &ParaSelector::Index(0),
            "{{MATH}} is positive per {{FIELD}}.",
            "The variable {{MATH}} remains positive according to {{FIELD}}!",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_l.replacements, 1);
        assert!(u_lead.contains(math_a));
        assert!(u_lead.contains(sdt_cite));
        let idx_l2 = DocumentIndex::parse(&u_lead).unwrap();
        assert!(!idx_l2.math_spans[0].wrapped_in_revision);
        assert_eq!(
            crate::accept::accept_all_revisions(&u_lead, &idx_l2)
                .map(|(s, _)| DocumentIndex::parse(&s).unwrap().paragraphs[0]
                    .final_text
                    .clone())
                .unwrap(),
            "The variable  remains positive according to (Doe, 2022)!"
        );
        assert!(
            crate::lint::lint_document(&u_lead, &idx_l2, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| i.code != "W007")
        );

        // 2. replace_all: true across multiple barriers sharing a single-run interior segment without PatchSet overlap.
        let doc_multi = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t xml:space="preserve">case </w:t></w:r>{math_a}<w:r>{rpr}<w:t xml:space="preserve"> end and case </w:t></w:r>{math_a}<w:r>{rpr}<w:t xml:space="preserve"> end</w:t></w:r></w:p>"#,
                r#"<w:p>{math_a}{math_b}</w:p>"#,
                r#"<w:p><w:r><w:t>Before</w:t></w:r><w:del w:id="9" w:author="A"><w:r><w:delText>old</w:delText></w:r></w:del><w:r><w:t>After</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Left</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t>Right</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">ab</w:t></w:r><m:oMath><m:r><m:t>cd</m:t></m:r></m:oMath><w:r><w:t>ef</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
            math_a = math_a,
            math_b = math_b,
        );
        let idx_m = DocumentIndex::parse(&doc_multi).unwrap();

        let (u_all, rep_all) = edit_replace_text(
            &doc_multi,
            &idx_m,
            &ParaSelector::Index(0),
            "case x end",
            "item x done",
            true,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_all.replacements, 2);
        let idx_all = DocumentIndex::parse(&u_all).unwrap();
        let p0_maths: Vec<_> = idx_all
            .math_spans
            .iter()
            .filter(|m| m.para_idx == Some(0))
            .collect();
        assert_eq!(p0_maths.len(), 2);
        assert!(p0_maths.iter().all(|m| !m.wrapped_in_revision));
        assert_eq!(
            crate::accept::accept_all_revisions(&u_all, &idx_all)
                .map(|(s, _)| DocumentIndex::parse(&s).unwrap().paragraphs[0]
                    .final_text
                    .clone())
                .unwrap(),
            "item  done and item  done"
        );
        assert!(
            crate::lint::lint_document(&u_all, &idx_all, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| i.code != "W007")
        );

        // Adjacent barriers with replace_all and empty-flank insertions at shared offset B0.end == B1.start.
        let (u_adj, rep_adj) = edit_replace_text(
            &doc_multi,
            &idx_m,
            &ParaSelector::Index(1),
            "{{MATH}}",
            "[{{MATH}}]",
            true,
            &EditOptions::default(),
        )
        .unwrap();
        assert_eq!(rep_adj.replacements, 2);
        let idx_adj = DocumentIndex::parse(&u_adj).unwrap();
        assert_eq!(idx_adj.paragraphs[1].final_text, "[][]");
        // Verify exact preserved math spans inside brackets:
        assert!(u_adj.contains(&format!("<w:t>[</w:t></w:r>{math_a}<w:r><w:t>]</w:t></w:r><w:r><w:t>[</w:t></w:r>{math_b}<w:r><w:t>]</w:t>")));

        // 3. Safety errors:
        // 3a. Dropped/added/reordered barrier tokens in Mode A.
        assert!(
            edit_replace_text(
                &doc_lead,
                &idx_lead,
                &ParaSelector::Index(0),
                "{{MATH}} is positive per {{FIELD}}.",
                "Dropped {{FIELD}}.",
                false,
                &opts_tracked,
            )
            .is_err()
        );
        assert!(
            edit_replace_text(
                &doc_lead,
                &idx_lead,
                &ParaSelector::Index(0),
                "{{MATH}} is positive per {{FIELD}}.",
                "{{FIELD}} then {{MATH}}.",
                false,
                &opts_tracked,
            )
            .is_err()
        );

        // 3b. Partial slicing inside barrier visible text in Mode B.
        let err_slice = edit_replace_text(
            &doc_multi,
            &idx_m,
            &ParaSelector::Index(4),
            "bc",
            "XY",
            false,
            &opts_tracked,
        )
        .unwrap_err();
        assert!(
            err_slice.to_string().contains("partially slice"),
            "{err_slice}"
        );

        // 3c. Missing barrier in Mode B new_text.
        let err_missing = edit_replace_text(
            &doc_multi,
            &idx_m,
            &ParaSelector::Index(4),
            "abcdef",
            "abXYef",
            false,
            &opts_tracked,
        )
        .unwrap_err();
        assert!(
            err_missing.to_string().contains("{{MATH}}"),
            "{err_missing}"
        );

        // 3d. Ambiguous alignment in Mode B new_text.
        let err_ambig = edit_replace_text(
            &doc_multi,
            &idx_m,
            &ParaSelector::Index(4),
            "abcdef",
            "xycdcdzw",
            false,
            &opts_tracked,
        )
        .unwrap_err();
        assert!(err_ambig.to_string().contains("ambiguous"), "{err_ambig}");

        // 3e. Mode B refuses to silently cross <w:del> or <w:tab/> (BarrierKind::Other).
        assert!(
            edit_replace_text(
                &doc_multi,
                &idx_m,
                &ParaSelector::Index(2),
                "BeforeAfter",
                "Changed",
                false,
                &opts_tracked,
            )
            .is_err()
        );
        assert!(
            edit_replace_text(
                &doc_multi,
                &idx_m,
                &ParaSelector::Index(3),
                "LeftRight",
                "Merged",
                false,
                &opts_tracked,
            )
            .is_err()
        );
        // Whereas {{BARRIER}} explicitly bridges Other when requested!
        let (u_tab, rep_tab) = edit_replace_text(
            &doc_multi,
            &idx_m,
            &ParaSelector::Index(3),
            "Left{{BARRIER}}Right",
            "Start{{BARRIER}}Finish",
            false,
            &EditOptions::default(),
        )
        .unwrap();
        assert_eq!(rep_tab.replacements, 1);
        assert!(u_tab.contains("<w:tab/>"));
        assert_eq!(
            DocumentIndex::parse(&u_tab).unwrap().paragraphs[3].final_text,
            "Start\tFinish"
        );
    }

    #[test]
    fn math_replace_track_then_edit_replace_text_works_in_both_orders_and_modes() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t xml:space="preserve">The energy is </w:t></w:r><m:oMath><m:r><m:t>E</m:t></m:r></m:oMath><w:r>{rpr}<w:t xml:space="preserve"> here.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r>{rpr}<w:t xml:space="preserve">From </w:t></w:r><m:oMath><m:r><m:t>a</m:t></m:r></m:oMath><w:r>{rpr}<w:t xml:space="preserve"> to </w:t></w:r><m:oMath><m:r><m:t>b</m:t></m:r></m:oMath><w:r>{rpr}<w:t>.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r>{rpr}<w:t xml:space="preserve">Before </w:t></w:r><w:ins w:id="50" w:author="A" w:date="2026-12-05T00:00:00Z"><m:oMath><m:r><m:t>z</m:t></m:r></m:oMath></w:ins><w:r>{rpr}<w:t xml:space="preserve"> after.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
        );

        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-06T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        // 1. Order B: `math replace --track` FIRST, then `edit replace-text --track` with {{MATH}} (Mode A).
        let (after_math, _) = crate::rich::replace_math_span(
            &doc,
            &crate::rich::MathSelector::ParaNth {
                para_idx: 0,
                nth: 0,
            },
            "mc^2",
            None,
            true,
            "Reviewer",
        )
        .unwrap();
        let idx_m = DocumentIndex::parse(&after_math).unwrap();
        assert_eq!(idx_m.math_spans.len(), 4);
        let (after_edit_a, rep_a) = edit_replace_text(
            &after_math,
            &idx_m,
            &ParaSelector::Index(0),
            "The energy is {{MATH}} here.",
            "Total energy is {{MATH}} there.",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_a.replacements, 1);
        let idx_a = DocumentIndex::parse(&after_edit_a).unwrap();
        assert_eq!(idx_a.math_spans.len(), 4);
        assert!(
            crate::lint::lint_document(&after_edit_a, &idx_a, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| !(i.code == "W007" && i.para_idx == Some(0)))
        );
        let (acc_a, acc_rep_a) =
            crate::accept::accept_all_revisions(&after_edit_a, &idx_a).unwrap();
        assert!(acc_rep_a.hazards.is_empty(), "{:?}", acc_rep_a.hazards);
        assert_eq!(
            DocumentIndex::parse(&acc_a).unwrap().paragraphs[0].final_text,
            "Total energy is  there."
        );

        // 2. Mode B (visible text across tracked math replacement) + multi-barrier interior segment.
        let (after_m2, _) = crate::rich::replace_math_span(
            &after_math,
            &crate::rich::MathSelector::ParaNth {
                para_idx: 1,
                nth: 1,
            },
            "c",
            None,
            true,
            "Reviewer",
        )
        .unwrap();
        let idx_m2 = DocumentIndex::parse(&after_m2).unwrap();
        let (after_edit_multi, rep_m) = edit_replace_text(
            &after_m2,
            &idx_m2,
            &ParaSelector::Index(1),
            "From {{MATH}} to {{MATH}}.",
            "Between {{MATH}} and {{MATH}}.",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_m.replacements, 1);
        let idx_em = DocumentIndex::parse(&after_edit_multi).unwrap();
        let (acc_m, acc_rep_m) =
            crate::accept::accept_all_revisions(&after_edit_multi, &idx_em).unwrap();
        assert!(acc_rep_m.hazards.is_empty(), "{:?}", acc_rep_m.hazards);
        assert_eq!(
            DocumentIndex::parse(&acc_m).unwrap().paragraphs[1].final_text,
            "Between  and ."
        );

        // Mode B on p0 after math replace --track ("mc2" is visible math text).
        let (after_mode_b, rep_b) = edit_replace_text(
            &after_math,
            &idx_m,
            &ParaSelector::Index(0),
            "The energy is mc2 here.",
            "Total energy is mc2 there.",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_b.replacements, 1);
        let idx_b = DocumentIndex::parse(&after_mode_b).unwrap();
        let (acc_b, acc_rep_b) =
            crate::accept::accept_all_revisions(&after_mode_b, &idx_b).unwrap();
        assert!(acc_rep_b.hazards.is_empty());
        assert_eq!(
            DocumentIndex::parse(&acc_b).unwrap().paragraphs[0].final_text,
            "Total energy is  there."
        );

        // 3. Active <w:ins><m:oMath>...</m:oMath></w:ins> acts as {{MATH}} barrier consistently.
        let idx_ins_math = DocumentIndex::parse(&doc).unwrap();
        let (after_ins_math, rep_im) = edit_replace_text(
            &doc,
            &idx_ins_math,
            &ParaSelector::Index(2),
            "Before {{MATH}} after.",
            "Start {{MATH}} end.",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_im.replacements, 1);
        let idx_im2 = DocumentIndex::parse(&after_ins_math).unwrap();
        let (acc_im, acc_rep_im) =
            crate::accept::accept_all_revisions(&after_ins_math, &idx_im2).unwrap();
        assert!(acc_rep_im.hazards.is_empty(), "{:?}", acc_rep_im.hazards);
        assert_eq!(
            DocumentIndex::parse(&acc_im).unwrap().paragraphs[2].final_text,
            "Start  end."
        );
    }

    #[test]
    fn splitting_ins_across_edit_paths_produces_well_formed_xml_and_unique_rev_ids() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            // p0: single and multi-match inside <w:ins>
            r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>pre foo mid foo post</w:t></w:r></w:ins></w:p>"#,
            // p1: cross-cluster (<w:r> + <w:ins>) with multiple runs inside <w:ins>
            r#"<w:p><w:r><w:t>alpha </w:t></w:r><w:ins w:id="6" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>beta gamma beta tail</w:t></w:r></w:ins></w:p>"#,
            // p2: <w:ins> containing only <m:oMath> for boundary inserts
            r#"<w:p><w:ins w:id="7" w:author="Alice" w:date="2026-11-01T00:00:00Z"><m:oMath><m:r><m:t>z</m:t></m:r></m:oMath></w:ins></w:p>"#,
            // p3: <w:ins> containing two <m:oMath> blocks for interior boundary insert
            r#"<w:p><w:ins w:id="8" w:author="Alice" w:date="2026-11-01T00:00:00Z"><m:oMath><m:r><m:t>a</m:t></m:r></m:oMath><m:oMath><m:r><m:t>b</m:t></m:r></m:oMath></w:ins></w:p>"#,
            // p4: partial <w:ins> clusters around <m:oMath> for edit_delete_paragraph
            r#"<w:p><w:ins w:id="9" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>one</w:t></w:r><m:oMath><m:r><m:t>q</m:t></m:r></m:oMath><w:r><w:t>two</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-06T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let opts_untracked_math = EditOptions {
            track_changes: false,
            ..opts_tracked.clone()
        };

        let assert_clean = crate::track::assert_clean_ins_xml;

        // Multi-match tracked replace_all inside <w:ins>
        let idx0 = DocumentIndex::parse(doc).unwrap();
        let (u_multi, _) = edit_replace_text(
            doc,
            &idx0,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts_tracked,
        )
        .unwrap();
        assert_clean(&u_multi, "multi_tracked");

        // Multi-match untracked rich math replace_all inside <w:ins>
        let (u_multi_math, _) = edit_replace_text(
            doc,
            &idx0,
            &ParaSelector::Index(0),
            "foo",
            "$x$",
            true,
            &opts_untracked_math,
        )
        .unwrap();
        let idx_mm = assert_clean(&u_multi_math, "multi_untracked_math");
        assert!(
            idx_mm
                .math_spans
                .iter()
                .filter(|m| m.para_idx == Some(0))
                .all(|m| !m.wrapped_in_revision)
        );

        // Single-match untracked rich math inside <w:ins>
        let (u_single_math, _) = edit_replace_text(
            doc,
            &idx0,
            &ParaSelector::Index(0),
            "foo",
            "$x$",
            false,
            &opts_untracked_math,
        )
        .unwrap();
        let idx_sm = assert_clean(&u_single_math, "single_untracked_math");
        assert!(
            idx_sm
                .math_spans
                .iter()
                .filter(|m| m.para_idx == Some(0))
                .all(|m| !m.wrapped_in_revision)
        );

        // Cross-cluster tracked replacement leaving tail inside <w:ins>
        let (u_cross, _) = edit_replace_text(
            doc,
            &idx0,
            &ParaSelector::Index(1),
            "alpha beta",
            "omega",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_clean(&u_cross, "cross_cluster_tracked");

        // Boundary insert right at start & end of <w:ins><m:oMath/></w:ins>
        let (u_bnd_edge, _) = edit_replace_text(
            doc,
            &idx0,
            &ParaSelector::Index(2),
            "{{MATH}}",
            "Start {{MATH}} end.",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_clean(&u_bnd_edge, "boundary_edge");

        // Boundary insert between two <m:oMath> inside <w:ins>
        let (u_bnd_mid, _) = edit_replace_text(
            doc,
            &idx0,
            &ParaSelector::Index(3),
            "{{MATH}}{{MATH}}",
            "{{MATH}} plus {{MATH}}",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_clean(&u_bnd_mid, "boundary_interior");

        // Delete paragraph containing <w:ins> split by <m:oMath>
        let (u_del_p, _) =
            edit_delete_paragraph(doc, &idx0, &ParaSelector::Index(4), &opts_tracked).unwrap();
        assert_clean(&u_del_p, "delete_para_partial_ins");
    }

    #[test]
    fn plain_and_markup_vert_align_warning_and_preserve_roundtrip() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Flux reaches 300 W m</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> see </w:t></w:r>"#,
            r#"<w:fldSimple w:instr="REF _Ref1 \h"><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>[1]</w:t></w:r></w:fldSimple>"#,
            r#"<w:r><w:t xml:space="preserve"> today.</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let sup_opts = |track: bool, word_diff: bool, mode: RichMode, preserve_vert_align: bool| {
            ReplaceTextOptions {
                base: EditOptions {
                    track_changes: track,
                    author: "Reviewer".to_string(),
                    date_iso: Some("2026-12-16T00:00:00Z".to_string()),
                    mode,
                    allow_citation_delete: false,
                    word_diff,
                    preserve_heading_props: false,
                },
                include_sdt: false,
                preserve_vert_align,
            }
        };

        // 1. Plain untracked without preserve -> flattens and emits structured warning.
        let (u_plain_warn, r_plain_warn) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            &sup_opts(false, true, RichMode::Plain, false),
        )
        .unwrap();
        assert_eq!(r_plain_warn.base.replacements, 1);
        assert_eq!(r_plain_warn.warnings.len(), 1);
        let w = &r_plain_warn.warnings[0];
        assert_eq!(w.code, "VERT_ALIGN_FLATTENED");
        assert_eq!(w.para_idx, 0);
        assert_eq!(w.old_vert_align_runs, 1);
        assert_eq!(w.new_vert_align_runs, 0);
        assert!(w.plain_mode);
        assert_eq!(
            w.affected_runs,
            vec![VertAlignRunInfo {
                vert_align: "superscript".to_string(),
                text: "−2".to_string(),
            }]
        );
        assert!(u_plain_warn.contains("Flux exceeds 300 W m−2"));

        // 2. Plain tracked word_diff=true without preserve -> deletes sup and inserts plain -> warns.
        let (u_tracked_warn, r_tracked_warn) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            &sup_opts(true, true, RichMode::Plain, false),
        )
        .unwrap();
        assert_eq!(r_tracked_warn.warnings.len(), 1);
        assert_eq!(r_tracked_warn.warnings[0].new_vert_align_runs, 0);
        assert!(u_tracked_warn.contains("<w:del "));

        // 3. Markup mode forgetting ^−2^ -> also emits warning (plain_mode=false).
        let (_, r_markup_warn) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            &sup_opts(false, true, RichMode::Markup, false),
        )
        .unwrap();
        assert_eq!(r_markup_warn.warnings.len(), 1);
        assert!(!r_markup_warn.warnings[0].plain_mode);

        // 4. Markup mode with explicit ^−2^ -> no warning.
        let (u_markup_ok, r_markup_ok) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m^−2^",
            false,
            &sup_opts(false, true, RichMode::Markup, false),
        )
        .unwrap();
        assert!(r_markup_ok.warnings.is_empty());
        assert!(u_markup_ok.contains(r#"<w:vertAlign w:val="superscript"/>"#));

        // 5. Plain untracked WITH preserve_vert_align=true -> keeps superscript, zero warnings.
        let (u_pres_plain, r_pres_plain) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            &sup_opts(false, true, RichMode::Plain, true),
        )
        .unwrap();
        assert!(r_pres_plain.warnings.is_empty());
        let idx_pres = DocumentIndex::parse(&u_pres_plain).unwrap();
        assert_eq!(
            idx_pres.paragraphs[0].final_text,
            "Flux exceeds 300 W m−2 see [1] today."
        );
        assert!(u_pres_plain.contains(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r>"#
        ));

        // 6. Plain tracked (word_diff=true) WITH preserve_vert_align=true -> only reaches->exceeds redlined.
        let (u_pres_wd, r_pres_wd) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            &sup_opts(true, true, RichMode::Plain, true),
        )
        .unwrap();
        assert!(r_pres_wd.warnings.is_empty());
        assert!(!u_pres_wd.contains("<w:delText>−2</w:delText>"));
        assert!(u_pres_wd.contains("<w:delText>reaches</w:delText>"));
        assert!(u_pres_wd.contains("<w:t>exceeds</w:t>"));
        assert!(u_pres_wd.contains(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r>"#
        ));

        // 7. Plain tracked (word_diff=false) WITH preserve_vert_align=true -> <w:ins> keeps superscript.
        let (u_pres_whole, r_pres_whole) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            &sup_opts(true, false, RichMode::Plain, true),
        )
        .unwrap();
        assert!(r_pres_whole.warnings.is_empty());
        assert_eq!(
            count_non_deleted_vert_align_spans_in_xml(&u_pres_whole),
            2 // 1 in replaced body + 1 in untouched citation field
        );

        // 8. Replacing across a citation field that itself contains superscript emits NO warning.
        let (u_cite_ok, r_cite_ok) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "see {{FIELD}} today.",
            "see {{FIELD}} now.",
            false,
            &sup_opts(false, true, RichMode::Plain, false),
        )
        .unwrap();
        assert!(r_cite_ok.warnings.is_empty());
        assert!(u_cite_ok.contains("[1]"));
    }

    #[test]
    fn preserve_vert_align_chemical_subscript_multi_unit_and_math_barrier() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">2 samples of CO</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="subscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> at 10</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> W m</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> in 2020</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">CO</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="subscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> in 2020</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Energy </w:t></w:r>"#,
            r#"<m:oMath><m:r><m:t>E</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t xml:space="preserve"> reaches 300 W m</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let make_opts = |track: bool, preserve: bool| ReplaceTextOptions {
            base: EditOptions {
                track_changes: track,
                author: "Reviewer".to_string(),
                date_iso: Some("2026-12-16T00:00:00Z".to_string()),
                mode: RichMode::Plain,
                allow_citation_delete: false,
                word_diff: true,
                preserve_heading_props: false,
            },
            include_sdt: false,
            preserve_vert_align: preserve,
        };

        // Untracked: preserves CO_2 subscript and both superscript −2s, leaves 3 and 2022 baseline.
        let (u0, r0) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "2 samples of CO2 at 10−2 W m−2 in 2020",
            "3 samples of CO2 at 10−2 W m−2 in 2022",
            false,
            &make_opts(false, true),
        )
        .unwrap();
        assert!(
            r0.warnings.is_empty(),
            "unexpected warnings: {:?}",
            r0.warnings
        );
        let idx0 = DocumentIndex::parse(&u0).unwrap();
        let p0_xml = idx0.paragraphs[0].span.slice(&u0);
        assert_eq!(count_non_deleted_vert_align_spans_in_xml(p0_xml), 3);
        assert!(p0_xml.contains("<w:t>3 samples of CO</w:t>"));
        assert!(p0_xml.contains("<w:t xml:space=\"preserve\"> in 2022</w:t>"));

        // Tracked word_diff=true: only "2" -> "3" and "2020" -> "2022" are redlined!
        let (u0_t, r0_t) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "2 samples of CO2 at 10−2 W m−2 in 2020",
            "3 samples of CO2 at 10−2 W m−2 in 2022",
            false,
            &make_opts(true, true),
        )
        .unwrap();
        assert!(r0_t.warnings.is_empty());
        let idx0_t = DocumentIndex::parse(&u0_t).unwrap();
        let p0_t_xml = idx0_t.paragraphs[0].span.slice(&u0_t);
        assert_eq!(count_non_deleted_vert_align_spans_in_xml(p0_t_xml), 3);
        assert!(p0_t_xml.contains("<w:delText>2</w:delText>"));
        assert!(p0_t_xml.contains("<w:delText>2020</w:delText>"));
        assert!(!p0_t_xml.contains("<w:delText>−2</w:delText>"));

        // Dropping/replacing CO2 with CH4 in 2022 must NOT subscript '2's in 2022, and MUST warn.
        let (u1, r1) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(1),
            "CO2 in 2020",
            "CH4 in 2022",
            false,
            &make_opts(false, true),
        )
        .unwrap();
        assert_eq!(r1.warnings.len(), 1);
        assert_eq!(r1.warnings[0].old_vert_align_runs, 1);
        assert_eq!(r1.warnings[0].new_vert_align_runs, 0);
        let idx1 = DocumentIndex::parse(&u1).unwrap();
        assert_eq!(
            count_non_deleted_vert_align_spans_in_xml(idx1.paragraphs[1].span.slice(&u1)),
            0
        );

        // Barrier-aware replacement across {{MATH}} preserves both <m:oMath> and superscript −2.
        let (u2, r2) = edit_replace_text_detailed(
            doc,
            &idx,
            &ParaSelector::Index(2),
            "{{MATH}} reaches 300 W m−2",
            "{{MATH}} exceeds 300 W m−2",
            false,
            &make_opts(false, true),
        )
        .unwrap();
        assert!(r2.warnings.is_empty());
        let idx2 = DocumentIndex::parse(&u2).unwrap();
        let p2_xml = idx2.paragraphs[2].span.slice(&u2);
        assert!(p2_xml.contains("<m:oMath>"));
        assert!(p2_xml.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(p2_xml.contains("<m:t>E</m:t>"));
        assert_eq!(idx2.paragraphs[2].final_text, "Energy  exceeds 300 W m−2");
    }

    #[test]
    fn insert_after_numbered_equation_strips_tabs_and_collapses_empty_ppr() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="4536"/><w:tab w:val="right" w:pos="9072"/></w:tabs></w:pPr><w:r><w:tab/></w:r><m:oMath><m:r><m:t>E=mc^2</m:t></m:r></m:oMath><w:r><w:tab/></w:r><w:r><w:t>(1)</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/><w:spacing w:after="120"/><w:tabs><w:tab w:val="center" w:pos="4536"/><w:tab w:val="right" w:pos="9072"/></w:tabs></w:pPr><w:r><w:tab/></w:r><m:oMath><m:r><m:t>F=ma</m:t></m:r></m:oMath><w:r><w:tab/></w:r><w:r><w:t>(2)</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        // 1. Default insert-after when <w:tabs> is the sole <w:pPr> child collapses <w:pPr>.
        let (u_collapsed, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "where E is energy.",
            &EditOptions::default(),
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_collapsed).unwrap();
        let idx_collapsed = DocumentIndex::parse(&u_collapsed).unwrap();
        assert_eq!(idx_collapsed.paragraphs.len(), 3);
        let anchor0 = idx_collapsed.paragraphs[0].span.slice(&u_collapsed);
        let inserted0 = idx_collapsed.paragraphs[1].span.slice(&u_collapsed);
        assert!(anchor0.contains("<w:tabs>"));
        assert!(!inserted0.contains("<w:tabs"));
        assert!(!inserted0.contains("<w:pPr"));
        assert!(inserted0.starts_with("<w:p><w:r>"));
        assert_eq!(idx_collapsed.paragraphs[1].final_text, "where E is energy.");

        // 2. Default insert-after when <w:pPr> also has BodyText/spacing preserves those and strips <w:tabs>.
        let (u_mixed, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(1),
            false,
            "where F is force.",
            &EditOptions::default(),
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_mixed).unwrap();
        let idx_mixed = DocumentIndex::parse(&u_mixed).unwrap();
        let inserted_mixed = idx_mixed.paragraphs[2].span.slice(&u_mixed);
        assert!(!inserted_mixed.contains("<w:tabs"));
        assert!(inserted_mixed.contains(r#"<w:pStyle w:val="BodyText"/>"#));
        assert!(inserted_mixed.contains(r#"<w:spacing w:after="120"/>"#));
        assert_eq!(idx_mixed.paragraphs[2].final_text, "where F is force.");

        // 3. Tracked insert-after after equation collapses base <w:pPr> cleanly before <w:rPr><w:ins .../>.
        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-03T00:00:00Z".to_string()),
            ..EditOptions::default()
        };
        let (u_tracked, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Tracked prose.",
            &opts_tracked,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_tracked).unwrap();
        let idx_tracked = DocumentIndex::parse(&u_tracked).unwrap();
        let inserted_tracked = idx_tracked.paragraphs[1].span.slice(&u_tracked);
        assert!(!inserted_tracked.contains("<w:tabs"));
        assert!(inserted_tracked.starts_with("<w:p><w:pPr><w:rPr><w:ins "));
        assert_eq!(idx_tracked.paragraphs[1].final_text, "Tracked prose.");

        // 4. Opt-in preserve_heading_props=true retains <w:tabs> when explicitly requested.
        let opts_preserve = EditOptions {
            preserve_heading_props: true,
            ..EditOptions::default()
        };
        let (u_preserve, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Kept tabs.",
            &opts_preserve,
        )
        .unwrap();
        let idx_preserve = DocumentIndex::parse(&u_preserve).unwrap();
        let inserted_preserve = idx_preserve.paragraphs[1].span.slice(&u_preserve);
        assert!(inserted_preserve.contains("<w:tabs>"));

        // 5. Direct edge-case checks on strip_inserted_para_layout_props.
        assert_eq!(strip_inserted_para_layout_props(""), "");
        assert_eq!(strip_inserted_para_layout_props("<w:pPr/>"), "");
        assert_eq!(
            strip_inserted_para_layout_props("<w:pPr><w:tabs/></w:pPr>"),
            ""
        );
        assert_eq!(
            strip_inserted_para_layout_props(
                r#"<w:pPr> <w:tabs><w:tab w:val="center" w:pos="4536"/></w:tabs> </w:pPr>"#
            ),
            ""
        );
    }

    #[test]
    fn delete_para_self_closing_empty_tc_and_sectpr_guards() {
        let opts_untracked = EditOptions::default();
        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-26T00:00:00Z".to_string()),
            ..EditOptions::default()
        };

        // 1. Tracked delete on <w:p/>, <w:p w14:paraId="..."/>, and <w:p></w:p> expands cleanly.
        let doc_empty = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
            r#"<w:p/>"#,
            r#"<w:p w14:paraId="AA11BB22"/>"#,
            r#"<w:p></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        for pidx in [0usize, 1, 2] {
            let idx = DocumentIndex::parse(doc_empty).unwrap();
            let (updated, _) =
                edit_delete_paragraph(doc_empty, &idx, &ParaSelector::Index(pidx), &opts_tracked)
                    .unwrap();
            wordx_span::verify_well_formed_xml(&updated).unwrap();
            assert!(!updated.contains("<w:p/><w:pPr"), "{updated}");
            assert!(!updated.contains("AA11BB22\"/><w:pPr"), "{updated}");
            let idx2 = DocumentIndex::parse(&updated).unwrap();
            assert_eq!(idx2.paragraphs.len(), 3);
            let p_xml = idx2.paragraphs[pidx].span.slice(&updated);
            assert!(p_xml.contains("<w:pPr><w:rPr><w:del "), "{p_xml}");
            assert!(p_xml.ends_with("</w:p>"), "{p_xml}");
        }

        // 2. Untracked delete refuses sole <w:p> in <w:tc> (including nested tables) but allows multi-para cell.
        let doc_tbl = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>SoleCell</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>MultiA</w:t></w:r></w:p><w:p><w:r><w:t>MultiB</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>OuterSole</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>InnerSole</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_tbl = DocumentIndex::parse(doc_tbl).unwrap();
        let err_sole =
            edit_delete_paragraph(doc_tbl, &idx_tbl, &ParaSelector::Index(0), &opts_untracked)
                .unwrap_err();
        assert!(
            err_sole.to_string().contains("sole paragraph"),
            "{err_sole}"
        );

        // Outer cell has 1 direct <w:p> + 1 nested <w:tbl>; deleting outer <w:p> must also refuse.
        let err_outer =
            edit_delete_paragraph(doc_tbl, &idx_tbl, &ParaSelector::Index(3), &opts_untracked)
                .unwrap_err();
        assert!(
            err_outer.to_string().contains("sole paragraph"),
            "{err_outer}"
        );

        // Tracked delete on sole cell paragraph keeps <w:p> inside <w:tc> and succeeds.
        let (u_tracked_sole, _) =
            edit_delete_paragraph(doc_tbl, &idx_tbl, &ParaSelector::Index(0), &opts_tracked)
                .unwrap();
        wordx_span::verify_well_formed_xml(&u_tracked_sole).unwrap();
        assert!(!u_tracked_sole.contains("<w:tc></w:tc>"));

        // Multi-para cell: deleting first succeeds, then deleting remaining sole paragraph refuses.
        let (u_multi, _) =
            edit_delete_paragraph(doc_tbl, &idx_tbl, &ParaSelector::Index(1), &opts_untracked)
                .unwrap();
        let idx_multi = DocumentIndex::parse(&u_multi).unwrap();
        let err_after = edit_delete_paragraph(
            &u_multi,
            &idx_multi,
            &ParaSelector::Index(1),
            &opts_untracked,
        )
        .unwrap_err();
        assert!(
            err_after.to_string().contains("sole paragraph"),
            "{err_after}"
        );

        // 3. Untracked delete refuses live <w:sectPr>, while tracked delete preserves <w:sectPr> & <w:pPrChange> in CT_PPr order.
        let doc_sect = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:sectPr><w:pgSz w:w="11906"/></w:sectPr><w:pPrChange w:id="9" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:pPr><w:rPr><w:b/></w:rPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Sec break</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pPrChange w:id="10" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Old change only</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_sect = DocumentIndex::parse(doc_sect).unwrap();
        let err_sect = edit_delete_paragraph(
            doc_sect,
            &idx_sect,
            &ParaSelector::Index(0),
            &opts_untracked,
        )
        .unwrap_err();
        assert!(err_sect.to_string().contains("<w:sectPr>"), "{err_sect}");

        // Historical <w:sectPr> inside <w:pPrChange> does NOT falsely trigger the live-sectPr guard.
        let (u_hist, _) = edit_delete_paragraph(
            doc_sect,
            &idx_sect,
            &ParaSelector::Index(1),
            &opts_untracked,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_hist).unwrap();

        // Tracked delete preserves live <w:sectPr> and <w:pPrChange> with <w:rPr><w:del .../></w:rPr> placed before them.
        let (u_sect_tracked, _) =
            edit_delete_paragraph(doc_sect, &idx_sect, &ParaSelector::Index(0), &opts_tracked)
                .unwrap();
        wordx_span::verify_well_formed_xml(&u_sect_tracked).unwrap();
        let idx_st = DocumentIndex::parse(&u_sect_tracked).unwrap();
        assert!(idx_st.revision_stats.duplicate_rev_ids.is_empty());
        let p0_xml = idx_st.paragraphs[0].span.slice(&u_sect_tracked);
        assert!(
            p0_xml.contains("<w:sectPr><w:pgSz w:w=\"11906\"/></w:sectPr>"),
            "{p0_xml}"
        );
        assert!(p0_xml.contains(r#"<w:pPrChange w:id="9""#), "{p0_xml}");
        let del_pos = p0_xml.find("<w:rPr><w:del ").unwrap();
        let sect_pos = p0_xml.find("<w:sectPr>").unwrap();
        let chg_pos = p0_xml.find("<w:pPrChange").unwrap();
        assert!(del_pos < sect_pos && sect_pos < chg_pos, "{p0_xml}");
    }

    #[test]
    fn insert_paragraph_strips_sectpr_and_ppr_change_even_when_preserving_heading_props() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/><w:sectPr><w:pgSz w:w="11906"/></w:sectPr><w:pPrChange w:id="15" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:pPr><w:rPr><w:b/></w:rPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr><w:pPrChange w:id="16" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr><w:r><w:t>Sole sect</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        for preserve_heading_props in [false, true] {
            let opts = EditOptions {
                track_changes: true,
                author: "Reviewer".to_string(),
                date_iso: Some("2026-12-26T00:00:00Z".to_string()),
                preserve_heading_props,
                ..EditOptions::default()
            };
            let (u1, _) = edit_insert_paragraph(
                doc,
                &idx,
                &ParaSelector::Index(0),
                false,
                "Inserted sibling.",
                &opts,
            )
            .unwrap();
            wordx_span::verify_well_formed_xml(&u1).unwrap();
            let idx1 = DocumentIndex::parse(&u1).unwrap();
            assert!(idx1.revision_stats.duplicate_rev_ids.is_empty());
            let inserted = idx1.paragraphs[1].span.slice(&u1);
            assert!(!inserted.contains("<w:sectPr"), "{inserted}");
            assert!(!inserted.contains("<w:pPrChange"), "{inserted}");
            assert_eq!(inserted.contains("Heading1"), preserve_heading_props);
        }

        // Anchor whose <w:pPr> has only <w:sectPr> and <w:pPrChange> collapses cleanly.
        let (u2, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(1),
            false,
            "Clean body.",
            &EditOptions::default(),
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&u2).unwrap();
        let inserted2 = idx2.paragraphs[2].span.slice(&u2);
        assert!(inserted2.starts_with("<w:p><w:r>"), "{inserted2}");
    }
}
