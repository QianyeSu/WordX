use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_omml::{MathFormatOptions, MathFormatReport, normalize_omml_xml_in_spans};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, escape_xml_attr};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::ooxml_props::{
    XmlChildElem, parse_direct_children, ppr_rank, render_empty_tag, rpr_rank, sect_rank,
    upsert_attr, upsert_ranked_elem, upsert_ranked_raw_elem,
};
use crate::sanitize::resolve_rel_target;
use crate::track::{FormatTrackOptions, PropChangeKind, TrackChangeBuilder, prop_children_changed};

/// Parses a font size in points (`12`, `10.5`, `12pt`) or standard Chinese
/// typographic names (`初号`..`小六`) into Word half-points (`sz` = `pt * 2`).
pub fn parse_font_size_pt(raw: &str) -> Result<f32, ReviewError> {
    let s = raw.trim();
    match s {
        "初号" => return Ok(42.0),
        "小初" => return Ok(36.0),
        "一号" => return Ok(26.0),
        "小一" => return Ok(24.0),
        "二号" => return Ok(22.0),
        "小二" => return Ok(18.0),
        "三号" => return Ok(16.0),
        "小三" => return Ok(15.0),
        "四号" => return Ok(14.0),
        "小四" => return Ok(12.0),
        "五号" => return Ok(10.5),
        "小五" => return Ok(9.0),
        "六号" => return Ok(7.5),
        "小六" => return Ok(6.5),
        _ => {}
    }
    let num_str = s
        .strip_suffix("pt")
        .or_else(|| s.strip_suffix("PT"))
        .unwrap_or(s)
        .trim();
    let pt = num_str
        .parse::<f32>()
        .map_err(|_| ReviewError::Edit(format!("invalid font size '{raw}'")))?;
    if pt <= 0.0 || pt > 1638.0 {
        return Err(ReviewError::Edit(format!(
            "font size '{raw}' out of range (0..1638 pt)"
        )));
    }
    Ok(pt)
}

/// Parses a non-negative finite point value (`0`, `6`, `12.5`, `6PT`, `12.5 pt`).
pub fn parse_pt_value(raw: &str) -> Result<f32, ReviewError> {
    let lower = raw.trim().to_ascii_lowercase();
    let num_str = lower.strip_suffix("pt").unwrap_or(lower.as_str()).trim();
    let pt = num_str
        .parse::<f32>()
        .map_err(|_| ReviewError::Edit(format!("invalid point value '{raw}'")))?;
    if !pt.is_finite() || pt < 0.0 || pt.is_sign_negative() {
        return Err(ReviewError::Edit(format!(
            "point value '{raw}' must be a finite non-negative number"
        )));
    }
    Ok(pt)
}

/// Parses a paragraph spacing value in points (`0`, `6`, `12.5`, `6pt`) or
/// length/twips units (`160tw`, `240twips`, `0.5in`, `1cm`, `10mm`) into points.
pub fn parse_space_pt(raw: &str) -> Result<f32, ReviewError> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.ends_with("twips")
        || lower.ends_with("tw")
        || lower.ends_with("in")
        || lower.ends_with("cm")
        || lower.ends_with("mm")
    {
        return Ok(parse_length_twips(raw)? as f32 / 20.0);
    }
    parse_pt_value(raw)
}

pub fn pt_to_half_pt(pt: f32) -> u16 {
    (pt * 2.0).round().max(1.0) as u16
}

/// Parses a length (`0.6in`, `2.54cm`, `25.4mm`, `12pt`, `864twips`, `560tw`, `0`) into twips (1/20 pt).
pub fn parse_length_twips(raw: &str) -> Result<u32, ReviewError> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "0" {
        return Ok(0);
    }
    let parse_non_neg = |v: &str, label: &str| -> Result<f32, ReviewError> {
        let n = v
            .trim()
            .parse::<f32>()
            .map_err(|_| ReviewError::Edit(format!("invalid {label} length '{raw}'")))?;
        if !n.is_finite() || n < 0.0 {
            return Err(ReviewError::Edit(format!(
                "{label} length '{raw}' must be a finite non-negative number"
            )));
        }
        Ok(n)
    };
    if let Some(v) = s.strip_suffix("twips") {
        return Ok(parse_non_neg(v, "twips")?.round() as u32);
    }
    if let Some(v) = s.strip_suffix("tw") {
        return Ok(parse_non_neg(v, "tw")?.round() as u32);
    }
    if let Some(v) = s.strip_suffix("in") {
        return Ok((parse_non_neg(v, "inch")? * 1440.0).round() as u32);
    }
    if let Some(v) = s.strip_suffix("cm") {
        return Ok((parse_non_neg(v, "cm")? * 566.9291).round() as u32);
    }
    if let Some(v) = s.strip_suffix("mm") {
        return Ok((parse_non_neg(v, "mm")? * 56.6929).round() as u32);
    }
    if let Some(v) = s.strip_suffix("pt") {
        return Ok((parse_non_neg(v, "pt")? * 20.0).round() as u32);
    }
    Err(ReviewError::Edit(format!(
        "invalid length '{raw}': expected suffix in, cm, mm, pt, tw, or twips"
    )))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndentSpec {
    Twips(u32),
    Chars(f32),
}

impl IndentSpec {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        let s = raw.trim().to_ascii_lowercase();
        if let Some(v) = s.strip_suffix("ch") {
            let ch = v
                .trim()
                .parse::<f32>()
                .map_err(|_| ReviewError::Edit(format!("invalid character indent '{raw}'")))?;
            if ch < 0.0 {
                return Err(ReviewError::Edit(format!(
                    "indent '{raw}' cannot be negative"
                )));
            }
            return Ok(Self::Chars(ch));
        }
        Ok(Self::Twips(parse_length_twips(raw)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSpacingSpec {
    Multiple(f32),
    ExactPt(f32),
    AtLeastPt(f32),
}

impl LineSpacingSpec {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        let s = raw.trim().to_ascii_lowercase();
        if let Some(v) = s
            .strip_prefix("atleast:")
            .or_else(|| s.strip_prefix("at-least:"))
            .or_else(|| s.strip_prefix(">="))
        {
            let pt_str = v.trim().strip_suffix("pt").unwrap_or(v.trim()).trim();
            let pt = pt_str
                .parse::<f32>()
                .map_err(|_| ReviewError::Edit(format!("invalid at-least line spacing '{raw}'")))?;
            if !pt.is_finite() || pt <= 0.0 {
                return Err(ReviewError::Edit(format!(
                    "at-least line spacing '{raw}' must be positive"
                )));
            }
            return Ok(Self::AtLeastPt(pt));
        }
        if let Some(v) = s.strip_prefix("exact:") {
            let pt_str = v.trim().strip_suffix("pt").unwrap_or(v.trim()).trim();
            let pt = pt_str
                .parse::<f32>()
                .map_err(|_| ReviewError::Edit(format!("invalid exact line spacing '{raw}'")))?;
            if !pt.is_finite() || pt <= 0.0 {
                return Err(ReviewError::Edit(format!(
                    "exact line spacing '{raw}' must be positive"
                )));
            }
            return Ok(Self::ExactPt(pt));
        }
        if let Some(v) = s.strip_suffix("pt") {
            let pt = v
                .trim()
                .parse::<f32>()
                .map_err(|_| ReviewError::Edit(format!("invalid exact line spacing '{raw}'")))?;
            if !pt.is_finite() || pt <= 0.0 {
                return Err(ReviewError::Edit(format!(
                    "exact line spacing '{raw}' must be positive"
                )));
            }
            return Ok(Self::ExactPt(pt));
        }
        let mult = s
            .parse::<f32>()
            .map_err(|_| ReviewError::Edit(format!("invalid line spacing '{raw}'")))?;
        if !mult.is_finite() || mult <= 0.0 {
            return Err(ReviewError::Edit(format!(
                "line spacing multiplier '{raw}' must be positive"
            )));
        }
        Ok(Self::Multiple(mult))
    }

    fn to_w_attrs(self) -> (u32, &'static str) {
        match self {
            Self::Multiple(m) => ((m * 240.0).round().max(1.0) as u32, "auto"),
            Self::ExactPt(pt) => ((pt * 20.0).round().max(1.0) as u32, "exact"),
            Self::AtLeastPt(pt) => ((pt * 20.0).round().max(1.0) as u32, "atLeast"),
        }
    }
}

pub fn normalize_color(raw: &str) -> Result<String, ReviewError> {
    let s = raw.trim();
    match s.to_ascii_lowercase().as_str() {
        "auto" => Ok("auto".to_string()),
        "black" => Ok("000000".to_string()),
        "white" => Ok("FFFFFF".to_string()),
        "red" => Ok("FF0000".to_string()),
        "blue" => Ok("0000FF".to_string()),
        "green" => Ok("008000".to_string()),
        "gray" | "grey" => Ok("808080".to_string()),
        other => {
            let hex = other.strip_prefix('#').unwrap_or(other);
            if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                Ok(hex.to_ascii_uppercase())
            } else {
                Err(ReviewError::Edit(format!(
                    "invalid color '{raw}': expected auto, named color, or 6-digit hex"
                )))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlignKind {
    Left,
    Center,
    Right,
    Both,
    Distribute,
}

impl AlignKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" | "start" => Ok(Self::Left),
            "center" => Ok(Self::Center),
            "right" | "end" => Ok(Self::Right),
            "justify" | "both" => Ok(Self::Both),
            "distribute" => Ok(Self::Distribute),
            _ => Err(ReviewError::Edit(format!(
                "invalid alignment '{raw}': expected left|center|right|justify|distribute"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Both => "both",
            Self::Distribute => "distribute",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocGridKind {
    Default,
    Lines,
    LinesAndChars,
    SnapToChars,
}

impl DocGridKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "none" => Ok(Self::Default),
            "lines" => Ok(Self::Lines),
            "lines-and-chars" | "lines_and_chars" | "linesandchars" => Ok(Self::LinesAndChars),
            "snap-to-chars" | "snap_to_chars" | "snaptochars" => Ok(Self::SnapToChars),
            _ => Err(ReviewError::Edit(format!(
                "invalid doc-grid '{raw}': expected default|lines|lines-and-chars|snap-to-chars"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Lines => "lines",
            Self::LinesAndChars => "linesAndChars",
            Self::SnapToChars => "snapToChars",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperKind {
    A4,
    Letter,
}

impl PaperKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a4" => Ok(Self::A4),
            "letter" => Ok(Self::Letter),
            _ => Err(ReviewError::Edit(format!(
                "invalid paper '{raw}': expected a4|letter"
            ))),
        }
    }

    fn dimensions_twips(self) -> (u32, u32) {
        match self {
            Self::A4 => (11906, 16838),
            Self::Letter => (12240, 15840),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrientationKind {
    Portrait,
    Landscape,
}

impl OrientationKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "portrait" => Ok(Self::Portrait),
            "landscape" => Ok(Self::Landscape),
            _ => Err(ReviewError::Edit(format!(
                "invalid orientation '{raw}': expected portrait|landscape"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineNumberMode {
    Continuous,
    Page,
    Section,
    None,
}

impl LineNumberMode {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continuous" => Ok(Self::Continuous),
            "page" => Ok(Self::Page),
            "section" => Ok(Self::Section),
            "none" | "off" => Ok(Self::None),
            _ => Err(ReviewError::Edit(format!(
                "invalid line-numbers '{raw}': expected continuous|page|section|none"
            ))),
        }
    }
}

/// Target paragraph selection scope for formatting operations.
#[derive(Debug, Clone)]
pub enum ParaScope {
    All { include_tables: bool },
    Range(usize, usize),
    Single(ParaSelector),
    List(Vec<ParaSelector>),
    Style(String),
}

pub fn resolve_scope(index: &DocumentIndex, scope: &ParaScope) -> Result<Vec<usize>, ReviewError> {
    match scope {
        ParaScope::All { include_tables } => Ok(index
            .paragraphs
            .iter()
            .filter(|p| *include_tables || !p.in_table)
            .map(|p| p.index)
            .collect()),
        ParaScope::Range(start, end_excl) => {
            let s = (*start).min(index.paragraphs.len());
            let e = (*end_excl).min(index.paragraphs.len());
            Ok((s..e).collect())
        }
        ParaScope::Single(sel) => Ok(vec![resolve_paragraph(index, sel)?.index]),
        ParaScope::List(selectors) => {
            let mut ids = BTreeSet::new();
            for sel in selectors {
                ids.insert(resolve_paragraph(index, sel)?.index);
            }
            Ok(ids.into_iter().collect())
        }
        ParaScope::Style(st) => {
            let ids: Vec<usize> = index
                .paragraphs
                .iter()
                .filter(|p| p.style.as_deref() == Some(st.as_str()))
                .map(|p| p.index)
                .collect();
            if ids.is_empty() {
                return Err(ReviewError::Edit(format!(
                    "no paragraphs matched style '{st}'"
                )));
            }
            Ok(ids)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TextFormatSpec {
    pub font: Option<String>,
    pub east_asia: Option<String>,
    pub size_pt: Option<f32>,
    pub color: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub caps: Option<Option<bool>>,
    pub underline: Option<Option<String>>,
    pub highlight: Option<Option<String>>,
    pub clear_char_spacing: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ParaFormatSpec {
    pub align: Option<AlignKind>,
    pub line_spacing: Option<LineSpacingSpec>,
    pub space_before_pt: Option<f32>,
    pub space_after_pt: Option<f32>,
    pub first_line: Option<IndentSpec>,
    pub hanging: Option<IndentSpec>,
    pub left_indent: Option<IndentSpec>,
    pub right_indent: Option<IndentSpec>,
    pub set_style: Option<String>,
    pub keep_next: Option<bool>,
    pub keep_lines: Option<bool>,
    pub page_break_before: Option<bool>,
    pub widow_control: Option<bool>,
    pub auto_space_cjk: Option<bool>,
    pub kinsoku: Option<bool>,
    pub overflow_punct: Option<bool>,
    pub bidi: Option<bool>,
    pub suppress_line_numbers: Option<bool>,
    pub outline_lvl: Option<Option<u8>>,
}

/// Character formatting overrides for the `LineNumber` style in `word/styles.xml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LineNumberStyleSpec {
    pub font: Option<String>,
    pub east_asia: Option<String>,
    pub size_pt: Option<f32>,
    pub color: Option<String>,
}

impl LineNumberStyleSpec {
    pub fn is_empty(&self) -> bool {
        self.font.is_none()
            && self.east_asia.is_none()
            && self.size_pt.is_none()
            && self.color.is_none()
    }
}

#[derive(Debug, Clone, Default)]
pub struct PageLayoutSpec {
    pub paper: Option<PaperKind>,
    pub orientation: Option<OrientationKind>,
    pub margin_top: Option<u32>,
    pub margin_bottom: Option<u32>,
    pub margin_left: Option<u32>,
    pub margin_right: Option<u32>,
    /// Binding gutter margin in twips (`w:gutter` on `<w:pgMar>`).
    pub margin_gutter: Option<u32>,
    pub line_numbers: Option<LineNumberMode>,
    pub line_number_style: Option<LineNumberStyleSpec>,
    pub doc_grid: Option<DocGridKind>,
    pub lines_per_page: Option<u32>,
    pub chars_per_line: Option<u32>,
    pub columns: Option<u32>,
    pub col_space_twips: Option<u32>,
    pub col_sep: Option<bool>,
}

impl PageLayoutSpec {
    /// Returns `true` when no section-level `<w:sectPr>` fields are specified.
    pub fn is_sect_empty(&self) -> bool {
        self.paper.is_none()
            && self.orientation.is_none()
            && self.margin_top.is_none()
            && self.margin_bottom.is_none()
            && self.margin_left.is_none()
            && self.margin_right.is_none()
            && self.margin_gutter.is_none()
            && self.line_numbers.is_none()
            && self.doc_grid.is_none()
            && self.lines_per_page.is_none()
            && self.chars_per_line.is_none()
            && self.columns.is_none()
            && self.col_space_twips.is_none()
            && self.col_sep.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FormatPreset {
    NatureManuscript,
    NatureCoverLetter,
    CnThesis,
}

impl FormatPreset {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nature-manuscript" => Ok(Self::NatureManuscript),
            "nature-cover-letter" => Ok(Self::NatureCoverLetter),
            "cn-thesis" => Ok(Self::CnThesis),
            _ => Err(ReviewError::Edit(format!(
                "unknown format preset '{raw}': expected nature-manuscript|nature-cover-letter|cn-thesis"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageLayoutSummary {
    pub width_twips: Option<u32>,
    pub height_twips: Option<u32>,
    pub orientation: String,
    pub margin_top_twips: Option<u32>,
    pub margin_bottom_twips: Option<u32>,
    pub margin_left_twips: Option<u32>,
    pub margin_right_twips: Option<u32>,
    /// Binding gutter margin in twips (`w:gutter` on `<w:pgMar>`).
    pub margin_gutter_twips: Option<u32>,
    pub line_numbers: Option<String>,
    pub doc_grid_type: Option<String>,
    pub doc_grid_line_pitch: Option<u32>,
    pub doc_grid_char_space: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col_space_twips: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col_sep: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParaFormatSummary {
    pub index: usize,
    pub style: Option<String>,
    pub align: Option<String>,
    pub line: Option<String>,
    pub line_rule: Option<String>,
    pub first_line: Option<String>,
    pub keep_next: Option<bool>,
    pub page_break_before: Option<bool>,
    pub widow_control: Option<bool>,
    pub auto_space_de: Option<bool>,
    pub auto_space_dn: Option<bool>,
    pub kinsoku: Option<bool>,
    pub overflow_punct: Option<bool>,
    pub bidi: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppress_line_numbers: Option<bool>,
    pub fonts: Vec<String>,
    pub sizes_pt: Vec<f32>,
    pub colors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatInspectReport {
    pub page_layout: Option<PageLayoutSummary>,
    /// Per-section geometry and margin summaries across all body sections.
    #[serde(default)]
    pub sections: Vec<crate::layout::SectionInfo>,
    /// Document-level `<w:mirrorMargins/>` status from `word/settings.xml`, when inspected with settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_margins: Option<bool>,
    /// Document-level `<w:evenAndOddHeaders/>` status from `word/settings.xml`, when inspected with settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub even_and_odd_headers: Option<bool>,
    pub font_counts: BTreeMap<String, usize>,
    pub size_pt_counts: BTreeMap<String, usize>,
    pub color_counts: BTreeMap<String, usize>,
    pub paragraphs: Vec<ParaFormatSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatReport {
    pub action: String,
    pub items_updated: usize,
}

/// Summary of a single paragraph whose stray `<w:outlineLvl>` was removed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CleanedOutlinePara {
    pub para_idx: usize,
    pub outline_lvl: u8,
    pub style: Option<String>,
    pub reason: String,
    pub preview: String,
}

/// Report returned by [`clean_stray_outline_levels`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CleanOutlineReport {
    pub dry_run: bool,
    pub scanned_with_outline_lvl: usize,
    pub cleaned_count: usize,
    pub preserved_heading_count: usize,
    pub para_indices: Vec<usize>,
    pub cleaned: Vec<CleanedOutlinePara>,
}

/// Inspects page layout, font/size/color distribution, and per-paragraph typography.
pub fn inspect_formatting(
    doc_xml: &str,
    index: &DocumentIndex,
    range: Option<(usize, usize)>,
) -> Result<FormatInspectReport, ReviewError> {
    inspect_formatting_impl(doc_xml, None, false, index, range)
}

/// Inspects page layout, per-section margins, `word/settings.xml` flags
/// (`mirror_margins` and `even_and_odd_headers`), font/size/color distribution,
/// and per-paragraph typography.
pub fn inspect_formatting_with_settings(
    doc_xml: &str,
    settings_xml: Option<&str>,
    index: &DocumentIndex,
    range: Option<(usize, usize)>,
) -> Result<FormatInspectReport, ReviewError> {
    inspect_formatting_impl(doc_xml, settings_xml, true, index, range)
}

fn inspect_formatting_impl(
    doc_xml: &str,
    settings_xml: Option<&str>,
    include_settings: bool,
    index: &DocumentIndex,
    range: Option<(usize, usize)>,
) -> Result<FormatInspectReport, ReviewError> {
    let mut font_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut size_pt_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut color_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut paragraphs = Vec::new();

    let (start_p, end_p) = range.unwrap_or((0, index.paragraphs.len()));
    let end_p = end_p.min(index.paragraphs.len());

    for p in &index.paragraphs {
        let p_xml = p.span.slice(doc_xml);
        let in_range = p.index >= start_p && p.index < end_p;
        let info = scan_para_formatting(
            p_xml,
            &mut font_counts,
            &mut size_pt_counts,
            &mut color_counts,
        )?;
        if in_range {
            paragraphs.push(ParaFormatSummary {
                index: p.index,
                style: p.style.clone(),
                align: info.align,
                line: info.line,
                line_rule: info.line_rule,
                first_line: info.first_line,
                keep_next: info.keep_next,
                page_break_before: info.page_break_before,
                widow_control: info.widow_control,
                auto_space_de: info.auto_space_de,
                auto_space_dn: info.auto_space_dn,
                kinsoku: info.kinsoku,
                overflow_punct: info.overflow_punct,
                bidi: info.bidi,
                suppress_line_numbers: info.suppress_line_numbers,
                fonts: info.unique_fonts,
                sizes_pt: info.unique_sizes_pt,
                colors: info.unique_colors,
            });
        }
    }

    let page_layout = extract_last_sect_summary(doc_xml)?;
    let (sections, mirror_margins, even_and_odd_headers) = if include_settings {
        (
            crate::layout::list_sections_with_settings(doc_xml, settings_xml)?,
            Some(wordx_span::settings::parse_mirror_margins(settings_xml)),
            Some(wordx_span::settings::parse_even_and_odd_headers(
                settings_xml,
            )),
        )
    } else {
        (crate::layout::list_sections(doc_xml)?, None, None)
    };
    Ok(FormatInspectReport {
        page_layout,
        sections,
        mirror_margins,
        even_and_odd_headers,
        font_counts,
        size_pt_counts,
        color_counts,
        paragraphs,
    })
}

struct ScannedParaFmt {
    align: Option<String>,
    line: Option<String>,
    line_rule: Option<String>,
    first_line: Option<String>,
    keep_next: Option<bool>,
    page_break_before: Option<bool>,
    widow_control: Option<bool>,
    auto_space_de: Option<bool>,
    auto_space_dn: Option<bool>,
    kinsoku: Option<bool>,
    overflow_punct: Option<bool>,
    bidi: Option<bool>,
    suppress_line_numbers: Option<bool>,
    unique_fonts: Vec<String>,
    unique_sizes_pt: Vec<f32>,
    unique_colors: Vec<String>,
}

fn push_uniq<T: PartialEq>(v: &mut Vec<T>, item: T) {
    if !v.contains(&item) {
        v.push(item);
    }
}

fn parse_on_off(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == "w:val" {
            return !crate::is_bytes_disabled_on_off(a.value.as_bytes());
        }
    }
    true
}

fn apply_scanned_ppr_elem(e: &quick_xml::events::BytesStart<'_>, out: &mut ScannedParaFmt) {
    match e.name().as_ref() {
        "w:jc" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val" {
                    out.align = Some(a.value.to_string());
                }
            }
        }
        "w:keepNext" => out.keep_next = Some(parse_on_off(e)),
        "w:pageBreakBefore" => out.page_break_before = Some(parse_on_off(e)),
        "w:widowControl" => out.widow_control = Some(parse_on_off(e)),
        "w:autoSpaceDE" => out.auto_space_de = Some(parse_on_off(e)),
        "w:autoSpaceDN" => out.auto_space_dn = Some(parse_on_off(e)),
        "w:kinsoku" => out.kinsoku = Some(parse_on_off(e)),
        "w:overflowPunct" => out.overflow_punct = Some(parse_on_off(e)),
        "w:bidi" => out.bidi = Some(parse_on_off(e)),
        "w:suppressLineNumbers" => out.suppress_line_numbers = Some(parse_on_off(e)),
        "w:spacing" => {
            for a in e.attributes().flatten() {
                match a.key.as_ref() {
                    "w:line" => out.line = Some(a.value.to_string()),
                    "w:lineRule" => out.line_rule = Some(a.value.to_string()),
                    _ => {}
                }
            }
        }
        "w:ind" => {
            for a in e.attributes().flatten() {
                let k = match a.key.as_ref() {
                    "w:firstLine" => "w:firstLine",
                    "w:firstLineChars" => "w:firstLineChars",
                    _ => continue,
                };
                out.first_line = Some(format!("{k}={}", a.value));
            }
        }
        _ => {}
    }
}

fn apply_scanned_rpr_elem(
    e: &quick_xml::events::BytesStart<'_>,
    run_fonts: &mut Vec<String>,
    run_sz: &mut Option<f32>,
    run_color: &mut Option<String>,
) {
    match e.name().as_ref() {
        "w:rFonts" => {
            for a in e.attributes().flatten() {
                if matches!(
                    a.key.as_ref(),
                    "w:ascii" | "w:hAnsi" | "w:eastAsia" | "w:cs"
                ) && let Ok(val) = wordx_span::decode_attr_value(&a)
                {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        push_uniq(run_fonts, trimmed.to_string());
                    }
                }
            }
        }
        "w:sz" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val"
                    && let Ok(hp) = a.value.parse::<f32>()
                {
                    *run_sz = Some(hp / 2.0);
                }
            }
        }
        "w:color" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val"
                    && let Ok(val) = wordx_span::decode_attr_value(&a)
                {
                    *run_color = Some(val.into_owned());
                }
            }
        }
        _ => {}
    }
}

fn scan_para_formatting(
    para_xml: &str,
    font_counts: &mut BTreeMap<String, usize>,
    size_pt_counts: &mut BTreeMap<String, usize>,
    color_counts: &mut BTreeMap<String, usize>,
) -> Result<ScannedParaFmt, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut out = ScannedParaFmt {
        align: None,
        line: None,
        line_rule: None,
        first_line: None,
        keep_next: None,
        page_break_before: None,
        widow_control: None,
        auto_space_de: None,
        auto_space_dn: None,
        kinsoku: None,
        overflow_punct: None,
        bidi: None,
        suppress_line_numbers: None,
        unique_fonts: Vec::new(),
        unique_sizes_pt: Vec::new(),
        unique_colors: Vec::new(),
    };

    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut math_depth = 0usize;
    let mut del_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut in_run = false;
    let mut rpr_depth = 0usize;
    let mut rpr_change_depth = 0usize;
    let mut run_has_wt = false;
    let mut run_fonts: Vec<String> = Vec::new();
    let mut run_sz: Option<f32> = None;
    let mut run_color: Option<String> = None;

    loop {
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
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
                match e.name().as_ref() {
                    "w:p" => p_depth += 1,
                    "w:pPr" if p_depth == 1 && !in_run => ppr_depth += 1,
                    "w:pPrChange" if p_depth == 1 && ppr_depth > 0 => ppr_change_depth += 1,
                    "m:oMath" | "m:oMathPara" => math_depth += 1,
                    "w:del" if ppr_depth == 0 => del_depth += 1,
                    "w:r"
                        if p_depth == 1 && ppr_depth == 0 && math_depth == 0 && del_depth == 0 =>
                    {
                        in_run = true;
                        rpr_depth = 0;
                        rpr_change_depth = 0;
                        run_has_wt = false;
                        run_fonts.clear();
                        run_sz = None;
                        run_color = None;
                    }
                    "w:rPr" if in_run => rpr_depth += 1,
                    "w:rPrChange" if in_run && rpr_depth > 0 => rpr_change_depth += 1,
                    "w:t" if in_run => run_has_wt = true,
                    _ if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        apply_scanned_ppr_elem(e, &mut out);
                    }
                    _ if in_run && rpr_depth == 1 && rpr_change_depth == 0 => {
                        apply_scanned_rpr_elem(e, &mut run_fonts, &mut run_sz, &mut run_color);
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 {
                    apply_scanned_ppr_elem(e, &mut out);
                } else if in_run && rpr_depth == 1 && rpr_change_depth == 0 {
                    apply_scanned_rpr_elem(e, &mut run_fonts, &mut run_sz, &mut run_color);
                } else if in_run && e.name().as_ref() == "w:t" {
                    run_has_wt = true;
                }
            }
            Event::End(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => p_depth = p_depth.saturating_sub(1),
                    "w:pPrChange" if p_depth == 1 => {
                        ppr_change_depth = ppr_change_depth.saturating_sub(1);
                    }
                    "w:pPr" if p_depth == 1 && !in_run => ppr_depth = ppr_depth.saturating_sub(1),
                    "m:oMath" | "m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                    "w:del" if ppr_depth == 0 => del_depth = del_depth.saturating_sub(1),
                    "w:rPrChange" if in_run => {
                        rpr_change_depth = rpr_change_depth.saturating_sub(1);
                    }
                    "w:rPr" if in_run => rpr_depth = rpr_depth.saturating_sub(1),
                    "w:r" if in_run => {
                        in_run = false;
                        rpr_depth = 0;
                        rpr_change_depth = 0;
                        if run_has_wt {
                            for f in run_fonts.drain(..) {
                                *font_counts.entry(f.clone()).or_insert(0) += 1;
                                push_uniq(&mut out.unique_fonts, f);
                            }
                            if let Some(sz) = run_sz.take() {
                                *size_pt_counts.entry(sz.to_string()).or_insert(0) += 1;
                                push_uniq(&mut out.unique_sizes_pt, sz);
                            }
                            if let Some(c) = run_color.take() {
                                *color_counts.entry(c.clone()).or_insert(0) += 1;
                                push_uniq(&mut out.unique_colors, c);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

fn find_sect_pr_spans(doc_xml: &str) -> Result<Vec<ByteSpan>, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut spans = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == "w:sectPr" => {
                if depth == 0 {
                    start = ev_start;
                }
                depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == "w:sectPr" => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        spans.push(ByteSpan { start, end: ev_end });
                    }
                }
            }
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == "w:sectPr" => {
                spans.push(ByteSpan {
                    start: ev_start,
                    end: ev_end,
                });
            }
            _ => {}
        }
    }
    Ok(spans)
}

fn extract_last_sect_summary(doc_xml: &str) -> Result<Option<PageLayoutSummary>, ReviewError> {
    let spans = find_sect_pr_spans(doc_xml)?;
    let Some(last) = spans.last() else {
        return Ok(None);
    };
    let (_, children) = parse_direct_children(last.slice(doc_xml), "w:sectPr")?;
    let mut summary = PageLayoutSummary {
        width_twips: None,
        height_twips: None,
        orientation: "portrait".to_string(),
        margin_top_twips: None,
        margin_bottom_twips: None,
        margin_left_twips: None,
        margin_right_twips: None,
        margin_gutter_twips: None,
        line_numbers: None,
        doc_grid_type: None,
        doc_grid_line_pitch: None,
        doc_grid_char_space: None,
        columns: None,
        col_space_twips: None,
        col_sep: None,
    };

    for ch in children {
        match ch.name.as_str() {
            "w:pgSz" => {
                for (k, v) in ch.attrs {
                    match k.as_str() {
                        "w:w" => summary.width_twips = v.parse().ok(),
                        "w:h" => summary.height_twips = v.parse().ok(),
                        "w:orient" => summary.orientation = v,
                        _ => {}
                    }
                }
            }
            "w:pgMar" => {
                for (k, v) in ch.attrs {
                    match k.as_str() {
                        "w:top" => summary.margin_top_twips = v.parse().ok(),
                        "w:bottom" => summary.margin_bottom_twips = v.parse().ok(),
                        "w:left" => summary.margin_left_twips = v.parse().ok(),
                        "w:right" => summary.margin_right_twips = v.parse().ok(),
                        "w:gutter" => summary.margin_gutter_twips = v.parse().ok(),
                        _ => {}
                    }
                }
            }
            "w:lnNumType" => {
                summary.line_numbers = ch
                    .attrs
                    .into_iter()
                    .find(|(k, _)| k == "w:restart")
                    .map(|(_, v)| v)
                    .or_else(|| Some("page".to_string()));
            }
            "w:cols" => {
                for (k, v) in ch.attrs {
                    match k.as_str() {
                        "w:num" => summary.columns = v.parse().ok(),
                        "w:space" => summary.col_space_twips = v.parse().ok(),
                        "w:sep" => {
                            summary.col_sep = Some(!matches!(v.trim(), "0" | "false" | "off"));
                        }
                        _ => {}
                    }
                }
            }
            "w:docGrid" => {
                for (k, v) in ch.attrs {
                    match k.as_str() {
                        "w:type" => summary.doc_grid_type = Some(v),
                        "w:linePitch" => summary.doc_grid_line_pitch = v.parse().ok(),
                        "w:charSpace" => summary.doc_grid_char_space = v.parse().ok(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Some(summary))
}

/// Appends character-level formatting (`<w:rPr>`) patches for `target_indices`
/// into `patches` without immediately applying `patches` to `doc_xml`.
///
/// Returns `(report, modified_para_indices)`.
pub fn format_text_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    target_indices: &[usize],
    spec: &TextFormatSpec,
    patches: &mut PatchSet,
) -> Result<(FormatReport, Vec<usize>), ReviewError> {
    format_text_into_patches_with_track(doc_xml, index, target_indices, spec, patches, None)
}

/// Appends character-level formatting (`<w:rPr>`) patches for `target_indices`
/// into `patches`, emitting `<w:rPrChange>` revisions when `tracker` is `Some`.
///
/// Returns `(report, modified_para_indices)`.
pub fn format_text_into_patches_with_track(
    doc_xml: &str,
    index: &DocumentIndex,
    target_indices: &[usize],
    spec: &TextFormatSpec,
    patches: &mut PatchSet,
    mut tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(FormatReport, Vec<usize>), ReviewError> {
    let mut updated_runs = 0usize;
    let mut modified_paras = Vec::new();

    for &p_idx in target_indices {
        let p = &index.paragraphs[p_idx];
        let base = p.span.start;
        let para_xml = p.span.slice(doc_xml);
        let para_runs_before = updated_runs;
        let mut reader = Reader::from_str(para_xml);
        reader.config_mut().trim_text(false);

        let mut p_depth = 0usize;
        let mut ppr_depth = 0usize;
        let mut math_depth = 0usize;
        let mut del_depth = 0usize;
        let mut fallback_depth = 0usize;
        let mut run_depth = 0usize;
        let mut complex_field_depth = 0usize;
        let mut after_separate = false;

        struct RunScan {
            open_tag_end: usize,
            rpr_span: Option<ByteSpan>,
            rpr_start: Option<usize>,
            rpr_depth: usize,
            rpr_change_depth: usize,
            has_wt: bool,
            has_fld_or_instr: bool,
            fld_begin: bool,
            fld_sep: bool,
            fld_end: bool,
        }
        let mut cur_run: Option<RunScan> = None;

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
                        "w:p" => p_depth += 1,
                        "w:pPr" if p_depth == 1 && run_depth == 0 => ppr_depth += 1,
                        "m:oMath" | "m:oMathPara" => math_depth += 1,
                        "w:del" if p_depth == 1 && ppr_depth == 0 => del_depth += 1,
                        "w:r"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0 =>
                        {
                            run_depth += 1;
                            if run_depth == 1 {
                                cur_run = Some(RunScan {
                                    open_tag_end: base + ev_end,
                                    rpr_span: None,
                                    rpr_start: None,
                                    rpr_depth: 0,
                                    rpr_change_depth: 0,
                                    has_wt: false,
                                    has_fld_or_instr: false,
                                    fld_begin: false,
                                    fld_sep: false,
                                    fld_end: false,
                                });
                            }
                        }
                        "w:rPr"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut() {
                                if r.rpr_change_depth == 0
                                    && r.rpr_depth == 0
                                    && r.rpr_span.is_none()
                                {
                                    r.rpr_start = Some(base + ev_start);
                                }
                                r.rpr_depth += 1;
                            }
                        }
                        "w:rPrChange"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut()
                                && r.rpr_depth > 0
                            {
                                r.rpr_change_depth += 1;
                            }
                        }
                        "w:t"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut()
                                && r.rpr_depth == 0
                                && r.rpr_change_depth == 0
                            {
                                r.has_wt = true;
                            }
                        }
                        "w:fldChar"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut()
                                && r.rpr_depth == 0
                                && r.rpr_change_depth == 0
                            {
                                r.has_fld_or_instr = true;
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "w:fldCharType" {
                                        match a.value.as_ref() {
                                            "begin" => r.fld_begin = true,
                                            "separate" => r.fld_sep = true,
                                            "end" => r.fld_end = true,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        "w:instrText" | "w:drawing" | "w:pict" | "w:object" | "w:ruby"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut()
                                && r.rpr_depth == 0
                                && r.rpr_change_depth == 0
                            {
                                r.has_fld_or_instr = true;
                            }
                        }
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth == 0
                        && p_depth == 1
                        && ppr_depth == 0
                        && math_depth == 0
                        && del_depth == 0
                        && run_depth == 1
                    {
                        match e.name().as_ref() {
                            "w:rPr" => {
                                if let Some(r) = cur_run.as_mut()
                                    && r.rpr_change_depth == 0
                                    && r.rpr_depth == 0
                                    && r.rpr_span.is_none()
                                {
                                    r.rpr_span = Some(ByteSpan {
                                        start: base + ev_start,
                                        end: base + ev_end,
                                    });
                                }
                            }
                            "w:t" => {
                                if let Some(r) = cur_run.as_mut()
                                    && r.rpr_depth == 0
                                    && r.rpr_change_depth == 0
                                {
                                    r.has_wt = true;
                                }
                            }
                            "w:fldChar" => {
                                if let Some(r) = cur_run.as_mut()
                                    && r.rpr_depth == 0
                                    && r.rpr_change_depth == 0
                                {
                                    r.has_fld_or_instr = true;
                                    for a in e.attributes().flatten() {
                                        if a.key.as_ref() == "w:fldCharType" {
                                            match a.value.as_ref() {
                                                "begin" => r.fld_begin = true,
                                                "separate" => r.fld_sep = true,
                                                "end" => r.fld_end = true,
                                                _ => {}
                                            }
                                        }
                                    }
                                }
                            }
                            "w:drawing" | "w:pict" | "w:object" | "w:ruby" | "w:instrText" => {
                                if let Some(r) = cur_run.as_mut()
                                    && r.rpr_depth == 0
                                    && r.rpr_change_depth == 0
                                {
                                    r.has_fld_or_instr = true;
                                }
                            }
                            _ => {}
                        }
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
                        "w:p" => p_depth = p_depth.saturating_sub(1),
                        "w:pPr" if p_depth == 1 && run_depth == 0 => {
                            ppr_depth = ppr_depth.saturating_sub(1);
                        }
                        "m:oMath" | "m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                        "w:del" if p_depth == 1 && ppr_depth == 0 => {
                            del_depth = del_depth.saturating_sub(1);
                        }
                        "w:rPrChange"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut() {
                                r.rpr_change_depth = r.rpr_change_depth.saturating_sub(1);
                            }
                        }
                        "w:rPr"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth == 1 =>
                        {
                            if let Some(r) = cur_run.as_mut()
                                && r.rpr_depth > 0
                            {
                                r.rpr_depth -= 1;
                                if r.rpr_depth == 0
                                    && let Some(rs) = r.rpr_start.take()
                                {
                                    r.rpr_span = Some(ByteSpan {
                                        start: rs,
                                        end: base + ev_end,
                                    });
                                }
                            }
                        }
                        "w:r"
                            if p_depth == 1
                                && ppr_depth == 0
                                && math_depth == 0
                                && del_depth == 0
                                && run_depth > 0 =>
                        {
                            run_depth -= 1;
                            if run_depth == 0
                                && let Some(r) = cur_run.take()
                            {
                                if r.fld_begin {
                                    complex_field_depth += 1;
                                    after_separate = false;
                                } else if r.fld_sep && complex_field_depth == 1 {
                                    after_separate = true;
                                } else if r.fld_end {
                                    complex_field_depth = complex_field_depth.saturating_sub(1);
                                    if complex_field_depth == 0 {
                                        after_separate = false;
                                    }
                                } else if !r.has_fld_or_instr
                                    && r.has_wt
                                    && (complex_field_depth == 0 || after_separate)
                                {
                                    let existing_rpr = r
                                        .rpr_span
                                        .map(|sp| sp.slice(doc_xml))
                                        .unwrap_or("<w:rPr/>");
                                    let (new_rpr, changed) = patch_rpr_xml_with_track(
                                        existing_rpr,
                                        spec,
                                        tracker.as_deref_mut(),
                                    )?;
                                    if r.rpr_span.is_none() && new_rpr == "<w:rPr></w:rPr>" {
                                        // Clearing absent attributes should not insert empty <w:rPr>.
                                    } else if changed
                                        || (tracker.is_none()
                                            && (new_rpr != existing_rpr || r.rpr_span.is_none()))
                                    {
                                        if let Some(sp) = r.rpr_span {
                                            patches.replace(sp, new_rpr);
                                        } else {
                                            patches.insert_at(r.open_tag_end, new_rpr);
                                        }
                                        updated_runs += 1;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if updated_runs > para_runs_before {
            modified_paras.push(p_idx);
        }
    }

    Ok((
        FormatReport {
            action: "format_text".to_string(),
            items_updated: updated_runs,
        },
        modified_paras,
    ))
}

/// Surgically updates character-level formatting (`<w:rPr>`) on normal text runs
/// inside the selected paragraph scope while strictly skipping `<m:oMath>`,
/// Zotero/EndNote `fldChar`/`instrText`, and `<w:del>`, and preserving superscripts.
pub fn format_text(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &TextFormatSpec,
) -> Result<(String, FormatReport), ReviewError> {
    format_text_with_track(doc_xml, index, scope, spec, None)
}

/// Surgically updates character-level formatting (`<w:rPr>`) with optional
/// `<w:rPrChange>` Track Changes emission when `track` is `Some`.
pub fn format_text_with_track(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &TextFormatSpec,
    track: Option<&FormatTrackOptions>,
) -> Result<(String, FormatReport), ReviewError> {
    let mut tracker = track.map(|t| t.builder_for_doc(doc_xml));
    format_text_with_tracker(doc_xml, index, scope, spec, tracker.as_mut())
}

fn format_text_with_tracker(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &TextFormatSpec,
    tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(String, FormatReport), ReviewError> {
    let target_indices = resolve_scope(index, scope)?;
    let mut patches = PatchSet::new();
    let (rep, _) = format_text_into_patches_with_track(
        doc_xml,
        index,
        &target_indices,
        spec,
        &mut patches,
        tracker,
    )?;

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };
    Ok((updated, rep))
}

pub(crate) fn patch_rpr_xml(
    existing_rpr: &str,
    spec: &TextFormatSpec,
) -> Result<String, ReviewError> {
    Ok(patch_rpr_xml_with_track(existing_rpr, spec, None)?.0)
}

pub(crate) fn patch_rpr_xml_with_track(
    existing_rpr: &str,
    spec: &TextFormatSpec,
    tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(String, bool), ReviewError> {
    let (_, mut children) = parse_direct_children(existing_rpr, "w:rPr")?;
    let prior_raw: Vec<(String, String)> = children
        .iter()
        .map(|c| (c.name.clone(), c.raw_xml.clone()))
        .collect();
    let is_super = children.iter().any(|c| {
        c.name == "w:vertAlign"
            && c.attrs
                .iter()
                .any(|(k, v)| k == "w:val" && (v == "superscript" || v == "subscript"))
    });

    if spec.font.is_some() || spec.east_asia.is_some() {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:rFonts")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();
        if let Some(ref f) = spec.font {
            upsert_attr(&mut attrs, "w:ascii", f);
            upsert_attr(&mut attrs, "w:hAnsi", f);
            upsert_attr(&mut attrs, "w:cs", f);
        }
        if let Some(ref ea) = spec.east_asia {
            // Never attach w:eastAsia onto superscript/subscript runs (avoids s^-1 glyph mismatch).
            if !is_super {
                upsert_attr(&mut attrs, "w:eastAsia", ea);
            }
        }
        upsert_ranked_elem(&mut children, "w:rFonts", attrs, rpr_rank);
    }

    if let Some(pt) = spec.size_pt {
        let hp = pt_to_half_pt(pt).to_string();
        upsert_ranked_elem(
            &mut children,
            "w:sz",
            vec![("w:val".to_string(), hp.clone())],
            rpr_rank,
        );
        upsert_ranked_elem(
            &mut children,
            "w:szCs",
            vec![("w:val".to_string(), hp)],
            rpr_rank,
        );
    }

    if let Some(ref color) = spec.color {
        upsert_ranked_elem(
            &mut children,
            "w:color",
            vec![("w:val".to_string(), color.clone())],
            rpr_rank,
        );
    }

    if let Some(b) = spec.bold {
        if b {
            upsert_ranked_elem(&mut children, "w:b", Vec::new(), rpr_rank);
            upsert_ranked_elem(&mut children, "w:bCs", Vec::new(), rpr_rank);
        } else {
            children.retain(|c| c.name != "w:b" && c.name != "w:bCs");
        }
    }

    if let Some(i) = spec.italic {
        if i {
            upsert_ranked_elem(&mut children, "w:i", Vec::new(), rpr_rank);
            upsert_ranked_elem(&mut children, "w:iCs", Vec::new(), rpr_rank);
        } else {
            children.retain(|c| c.name != "w:i" && c.name != "w:iCs");
        }
    }

    if let Some(caps) = spec.caps {
        match caps {
            Some(true) => upsert_ranked_elem(&mut children, "w:caps", Vec::new(), rpr_rank),
            Some(false) => upsert_ranked_elem(
                &mut children,
                "w:caps",
                vec![("w:val".to_string(), "0".to_string())],
                rpr_rank,
            ),
            None => children.retain(|c| c.name != "w:caps"),
        }
    }

    if let Some(ref u) = spec.underline {
        match u {
            Some(val) => {
                upsert_ranked_elem(
                    &mut children,
                    "w:u",
                    vec![("w:val".to_string(), val.clone())],
                    rpr_rank,
                );
            }
            None => children.retain(|c| c.name != "w:u"),
        }
    }

    if let Some(ref hl) = spec.highlight {
        match hl {
            Some(val) => {
                upsert_ranked_elem(
                    &mut children,
                    "w:highlight",
                    vec![("w:val".to_string(), val.clone())],
                    rpr_rank,
                );
            }
            None => children.retain(|c| c.name != "w:highlight"),
        }
    }

    if spec.clear_char_spacing {
        children.retain(|c| c.name != "w:spacing" && c.name != "w:w");
    }

    let changed = prop_children_changed(
        PropChangeKind::RPr,
        prior_raw.iter().map(|(n, r)| (n.as_str(), r.as_str())),
        children
            .iter()
            .map(|c| (c.name.as_str(), c.raw_xml.as_str())),
    );
    if changed && let Some(tb) = tracker {
        let change_xml = tb.build_prop_change_from_raw_children(PropChangeKind::RPr, &prior_raw);
        upsert_ranked_raw_elem(&mut children, "w:rPrChange", change_xml, rpr_rank);
    }

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    Ok((format!("<w:rPr>{inner}</w:rPr>"), changed))
}

fn apply_left_indent(attrs: &mut Vec<(String, String)>, indent: IndentSpec) {
    match indent {
        IndentSpec::Twips(t) => {
            attrs.retain(|(k, _)| k != "w:leftChars");
            upsert_attr(attrs, "w:left", &t.to_string());
        }
        IndentSpec::Chars(ch) => {
            let ch_units = (ch * 100.0).round() as u32;
            let twips = (ch * 240.0).round() as u32;
            upsert_attr(attrs, "w:leftChars", &ch_units.to_string());
            upsert_attr(attrs, "w:left", &twips.to_string());
        }
    }
}

fn find_direct_ppr_start(para_xml: &str) -> Result<Option<usize>, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => return Ok(None),
            Event::Start(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:pPr" {
                    return Ok(Some(ev_start));
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:pPr" {
                    return Ok(Some(ev_start));
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(None);
                }
            }
            _ => {}
        }
    }
}

/// Appends paragraph-level formatting (`<w:pPr>`) patches for `target_indices`
/// into `patches` without immediately applying `patches` to `doc_xml`.
///
/// Returns `(report, modified_para_indices)`.
pub fn format_para_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    target_indices: &[usize],
    spec: &ParaFormatSpec,
    patches: &mut PatchSet,
) -> Result<(FormatReport, Vec<usize>), ReviewError> {
    format_para_with_clear_tabs_into_patches_with_track(
        doc_xml,
        index,
        target_indices,
        spec,
        false,
        patches,
        None,
    )
}

/// Appends paragraph-level formatting (`<w:pPr>`) patches with optional `<w:tabs>`
/// removal into `patches` without immediately applying `patches` to `doc_xml`.
///
/// Returns `(report, modified_para_indices)`.
pub fn format_para_with_clear_tabs_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    target_indices: &[usize],
    spec: &ParaFormatSpec,
    clear_tabs: bool,
    patches: &mut PatchSet,
) -> Result<(FormatReport, Vec<usize>), ReviewError> {
    format_para_with_clear_tabs_into_patches_with_track(
        doc_xml,
        index,
        target_indices,
        spec,
        clear_tabs,
        patches,
        None,
    )
}

/// Appends paragraph-level formatting (`<w:pPr>`) patches with optional `<w:tabs>`
/// removal into `patches`, emitting `<w:pPrChange>` revisions when `tracker` is `Some`.
///
/// Returns `(report, modified_para_indices)`.
pub fn format_para_with_clear_tabs_into_patches_with_track(
    doc_xml: &str,
    index: &DocumentIndex,
    target_indices: &[usize],
    spec: &ParaFormatSpec,
    clear_tabs: bool,
    patches: &mut PatchSet,
    mut tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(FormatReport, Vec<usize>), ReviewError> {
    if spec.first_line.is_some() && spec.hanging.is_some() {
        return Err(ReviewError::Edit(
            "--first-line and --hanging are mutually exclusive; specify at most one".to_string(),
        ));
    }
    let mut updated_paras = 0usize;
    let mut modified_paras = Vec::new();

    for &p_idx in target_indices {
        let p = &index.paragraphs[p_idx];
        let para_xml = p.span.slice(doc_xml);
        let open_end = crate::comments::find_open_tag_end(para_xml)
            .map(|i| p.span.start + i + 1)
            .ok_or_else(|| ReviewError::Edit(format!("malformed <w:p> at p{p_idx}")))?;

        let (ppr_span, existing_ppr) = if let Some(ppr_end) = p.p_pr_end {
            if let Some(rel_start) = find_direct_ppr_start(para_xml)? {
                let sp = ByteSpan {
                    start: p.span.start + rel_start,
                    end: ppr_end,
                };
                (Some(sp), sp.slice(doc_xml).to_string())
            } else {
                (None, "<w:pPr/>".to_string())
            }
        } else {
            (None, "<w:pPr/>".to_string())
        };

        let (new_ppr, changed) = patch_ppr_xml_with_opts_and_track(
            &existing_ppr,
            spec,
            clear_tabs,
            tracker.as_deref_mut(),
        )?;
        if ppr_span.is_none() && new_ppr == "<w:pPr></w:pPr>" {
            // Clearing absent paragraph properties should not insert empty <w:pPr>.
        } else if changed || (tracker.is_none() && (new_ppr != existing_ppr || ppr_span.is_none()))
        {
            if let Some(sp) = ppr_span {
                patches.replace(sp, new_ppr);
            } else if para_xml.ends_with("/>") {
                // Convert self-closing <w:p .../> into <w:p ...>{new_ppr}</w:p> preserving attributes.
                let prefix = para_xml
                    .trim_end()
                    .strip_suffix("/>")
                    .unwrap_or("<w:p")
                    .trim_end();
                patches.replace(p.span, format!("{prefix}>{new_ppr}</w:p>"));
            } else {
                patches.insert_at(open_end, new_ppr);
            }
            updated_paras += 1;
            modified_paras.push(p_idx);
        }
    }

    Ok((
        FormatReport {
            action: "format_para".to_string(),
            items_updated: updated_paras,
        },
        modified_paras,
    ))
}

/// Surgically updates paragraph-level properties (`<w:pPr>`) across `scope`,
/// merging `<w:spacing>` / `<w:ind>` attributes and preserving unrelated tags.
pub fn format_para(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &ParaFormatSpec,
) -> Result<(String, FormatReport), ReviewError> {
    format_para_with_clear_tabs(doc_xml, index, scope, spec, false)
}

/// Applies paragraph formatting with optional `<w:tabs>` removal (`clear_tabs = true`).
pub fn format_para_with_clear_tabs(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &ParaFormatSpec,
    clear_tabs: bool,
) -> Result<(String, FormatReport), ReviewError> {
    format_para_with_clear_tabs_tracked(doc_xml, index, scope, spec, clear_tabs, None)
}

/// Applies paragraph formatting with optional `<w:tabs>` removal and optional
/// `<w:pPrChange>` Track Changes emission when `track` is `Some`.
pub fn format_para_with_clear_tabs_tracked(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &ParaFormatSpec,
    clear_tabs: bool,
    track: Option<&FormatTrackOptions>,
) -> Result<(String, FormatReport), ReviewError> {
    let mut tracker = track.map(|t| t.builder_for_doc(doc_xml));
    format_para_with_clear_tabs_tracker(doc_xml, index, scope, spec, clear_tabs, tracker.as_mut())
}

fn format_para_with_clear_tabs_tracker(
    doc_xml: &str,
    index: &DocumentIndex,
    scope: &ParaScope,
    spec: &ParaFormatSpec,
    clear_tabs: bool,
    tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(String, FormatReport), ReviewError> {
    if spec.first_line.is_some() && spec.hanging.is_some() {
        return Err(ReviewError::Edit(
            "--first-line and --hanging are mutually exclusive; specify at most one".to_string(),
        ));
    }
    let target_indices = resolve_scope(index, scope)?;
    let mut patches = PatchSet::new();
    let (rep, _) = format_para_with_clear_tabs_into_patches_with_track(
        doc_xml,
        index,
        &target_indices,
        spec,
        clear_tabs,
        &mut patches,
        tracker,
    )?;

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };
    Ok((updated, rep))
}

fn patch_ppr_xml_with_opts_and_track(
    existing_ppr: &str,
    spec: &ParaFormatSpec,
    clear_tabs: bool,
    tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(String, bool), ReviewError> {
    if spec.first_line.is_some() && spec.hanging.is_some() {
        return Err(ReviewError::Edit(
            "--first-line and --hanging are mutually exclusive; specify at most one".to_string(),
        ));
    }
    let (_, mut children) = parse_direct_children(existing_ppr, "w:pPr")?;
    let prior_raw: Vec<(String, String)> = children
        .iter()
        .map(|c| (c.name.clone(), c.raw_xml.clone()))
        .collect();

    if clear_tabs {
        children.retain(|c| c.name != "w:tabs");
    }

    if let Some(ref st) = spec.set_style {
        upsert_ranked_elem(
            &mut children,
            "w:pStyle",
            vec![("w:val".to_string(), st.clone())],
            ppr_rank,
        );
    }

    if let Some(kn) = spec.keep_next {
        if kn {
            upsert_ranked_elem(&mut children, "w:keepNext", Vec::new(), ppr_rank);
        } else {
            children.retain(|c| c.name != "w:keepNext");
        }
    }

    if let Some(kl) = spec.keep_lines {
        if kl {
            upsert_ranked_elem(&mut children, "w:keepLines", Vec::new(), ppr_rank);
        } else {
            children.retain(|c| c.name != "w:keepLines");
        }
    }

    let set_on_off = |children: &mut Vec<XmlChildElem>, tag: &str, val: bool| {
        upsert_ranked_elem(
            children,
            tag,
            vec![("w:val".to_string(), if val { "1" } else { "0" }.to_string())],
            ppr_rank,
        );
    };

    if let Some(pbb) = spec.page_break_before {
        set_on_off(&mut children, "w:pageBreakBefore", pbb);
    }
    if let Some(wc) = spec.widow_control {
        set_on_off(&mut children, "w:widowControl", wc);
    }

    if let Some(kn) = spec.kinsoku {
        set_on_off(&mut children, "w:kinsoku", kn);
    }
    if let Some(op) = spec.overflow_punct {
        set_on_off(&mut children, "w:overflowPunct", op);
    }
    if let Some(as_cjk) = spec.auto_space_cjk {
        set_on_off(&mut children, "w:autoSpaceDE", as_cjk);
        set_on_off(&mut children, "w:autoSpaceDN", as_cjk);
    }
    if let Some(bd) = spec.bidi {
        set_on_off(&mut children, "w:bidi", bd);
    }
    if let Some(sln) = spec.suppress_line_numbers {
        set_on_off(&mut children, "w:suppressLineNumbers", sln);
    }

    if spec.line_spacing.is_some()
        || spec.space_before_pt.is_some()
        || spec.space_after_pt.is_some()
    {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:spacing")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();
        if let Some(ls) = spec.line_spacing {
            let (line_val, rule) = ls.to_w_attrs();
            upsert_attr(&mut attrs, "w:line", &line_val.to_string());
            upsert_attr(&mut attrs, "w:lineRule", rule);
        }
        if let Some(sb) = spec.space_before_pt {
            let twips = (sb * 20.0).round().max(0.0) as u32;
            upsert_attr(&mut attrs, "w:before", &twips.to_string());
        }
        if let Some(sa) = spec.space_after_pt {
            let twips = (sa * 20.0).round().max(0.0) as u32;
            upsert_attr(&mut attrs, "w:after", &twips.to_string());
        }
        upsert_ranked_elem(&mut children, "w:spacing", attrs, ppr_rank);
    }

    if spec.first_line.is_some()
        || spec.hanging.is_some()
        || spec.left_indent.is_some()
        || spec.right_indent.is_some()
    {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:ind")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();

        if let Some(fl) = spec.first_line {
            attrs.retain(|(k, _)| k != "w:hanging" && k != "w:hangingChars");
            match fl {
                IndentSpec::Twips(t) => {
                    attrs.retain(|(k, _)| k != "w:firstLineChars");
                    upsert_attr(&mut attrs, "w:firstLine", &t.to_string());
                }
                IndentSpec::Chars(ch) => {
                    let ch_units = (ch * 100.0).round() as u32;
                    let twips = (ch * 240.0).round() as u32;
                    upsert_attr(&mut attrs, "w:firstLineChars", &ch_units.to_string());
                    upsert_attr(&mut attrs, "w:firstLine", &twips.to_string());
                }
            }
        }
        if let Some(hg) = spec.hanging {
            attrs.retain(|(k, _)| k != "w:firstLine" && k != "w:firstLineChars");
            match hg {
                IndentSpec::Twips(t) => {
                    attrs.retain(|(k, _)| k != "w:hangingChars");
                    upsert_attr(&mut attrs, "w:hanging", &t.to_string());
                }
                IndentSpec::Chars(ch) => {
                    let ch_units = (ch * 100.0).round() as u32;
                    let twips = (ch * 240.0).round() as u32;
                    upsert_attr(&mut attrs, "w:hangingChars", &ch_units.to_string());
                    upsert_attr(&mut attrs, "w:hanging", &twips.to_string());
                }
            }
            if spec.left_indent.is_none() {
                let left_missing_or_zero = match attrs.iter().find(|(k, _)| k == "w:left") {
                    None => true,
                    Some((_, v)) => v.trim() == "0",
                };
                if left_missing_or_zero {
                    apply_left_indent(&mut attrs, hg);
                }
            }
        }
        if let Some(li) = spec.left_indent {
            apply_left_indent(&mut attrs, li);
        }
        if let Some(ri) = spec.right_indent {
            match ri {
                IndentSpec::Twips(t) => upsert_attr(&mut attrs, "w:right", &t.to_string()),
                IndentSpec::Chars(ch) => {
                    let ch_units = (ch * 100.0).round() as u32;
                    let twips = (ch * 240.0).round() as u32;
                    upsert_attr(&mut attrs, "w:rightChars", &ch_units.to_string());
                    upsert_attr(&mut attrs, "w:right", &twips.to_string());
                }
            }
        }
        upsert_ranked_elem(&mut children, "w:ind", attrs, ppr_rank);
    }

    if let Some(al) = spec.align {
        upsert_ranked_elem(
            &mut children,
            "w:jc",
            vec![("w:val".to_string(), al.as_w_val().to_string())],
            ppr_rank,
        );
    }

    if let Some(ol) = spec.outline_lvl {
        match ol {
            Some(lvl) => {
                if lvl > 9 {
                    return Err(ReviewError::Edit(format!(
                        "invalid outline_lvl {lvl} (expected 0..=9; use 9 to clear heading level)"
                    )));
                }
                upsert_ranked_elem(
                    &mut children,
                    "w:outlineLvl",
                    vec![("w:val".to_string(), lvl.to_string())],
                    ppr_rank,
                );
            }
            None => children.retain(|c| c.name != "w:outlineLvl"),
        }
    }

    let changed = prop_children_changed(
        PropChangeKind::PPr,
        prior_raw.iter().map(|(n, r)| (n.as_str(), r.as_str())),
        children
            .iter()
            .map(|c| (c.name.as_str(), c.raw_xml.as_str())),
    );
    if changed && let Some(tb) = tracker {
        let change_xml = tb.build_prop_change_from_raw_children(PropChangeKind::PPr, &prior_raw);
        upsert_ranked_raw_elem(&mut children, "w:pPrChange", change_xml, ppr_rank);
    }

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    Ok((format!("<w:pPr>{inner}</w:pPr>"), changed))
}

fn find_inline_outline_lvl_spans(
    para_xml: &str,
    para_start: usize,
) -> Result<Vec<(ByteSpan, u8)>, ReviewError> {
    if !para_xml.contains("outlineLvl") {
        return Ok(Vec::new());
    }
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut out = Vec::new();
    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut open_outline: Option<(usize, Option<u8>)> = None;

    let parse_lvl = |e: &quick_xml::events::BytesStart<'_>| -> Option<u8> {
        for a in e.attributes().flatten() {
            if a.key.as_ref() == "w:val"
                && let Ok(v) = a.value.trim().parse::<u8>()
            {
                return Some(v);
            }
        }
        None
    };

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
                    "w:p" => p_depth += 1,
                    "w:pPr" if p_depth == 1 && ppr_depth == 0 => ppr_depth = 1,
                    "w:pPrChange" if p_depth == 1 && ppr_depth >= 1 => ppr_depth += 1,
                    "w:outlineLvl" if p_depth == 1 && ppr_depth == 1 => {
                        open_outline = Some((ev_start, parse_lvl(e)));
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 1
                    && e.name().as_ref() == "w:outlineLvl"
                    && let Some(lvl) = parse_lvl(e)
                {
                    out.push((
                        ByteSpan {
                            start: para_start + ev_start,
                            end: para_start + ev_end,
                        },
                        lvl,
                    ));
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
                    "w:outlineLvl" if p_depth == 1 && ppr_depth == 1 => {
                        if let Some((st, Some(lvl))) = open_outline.take() {
                            out.push((
                                ByteSpan {
                                    start: para_start + st,
                                    end: para_start + ev_end,
                                },
                                lvl,
                            ));
                        }
                    }
                    "w:pPrChange" if p_depth == 1 && ppr_depth > 1 => {
                        ppr_depth = ppr_depth.saturating_sub(1);
                    }
                    "w:pPr" if p_depth == 1 && ppr_depth == 1 => {
                        break;
                    }
                    "w:p" => {
                        p_depth = p_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

/// Scans body and table paragraphs for inline `<w:outlineLvl w:val="0..8"/>` on `<w:pPr>` and
/// surgically removes it from non-heading paragraphs (body prose, captions, list fragments,
/// and bibliography entries) while leaving authentic headings and `w:val="9"` overrides intact.
pub fn clean_stray_outline_levels(
    doc_xml: &str,
    styles_xml: Option<&str>,
    dry_run: bool,
) -> Result<(String, CleanOutlineReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let styles_cat = styles_xml
        .map(crate::styles::parse_styles_runtime_catalog)
        .transpose()?;

    let bib_field_paras = crate::lint::collect_bibliography_field_para_indices(&index);

    let mut patches = PatchSet::new();
    let mut report = CleanOutlineReport {
        dry_run,
        ..Default::default()
    };

    for p in &index.paragraphs {
        let para_xml = p.span.slice(doc_xml);
        let spans = find_inline_outline_lvl_spans(para_xml, p.span.start)?;
        let heading_spans: Vec<(ByteSpan, u8)> =
            spans.into_iter().filter(|(_, lvl)| *lvl <= 8).collect();
        if heading_spans.is_empty() {
            continue;
        }
        let first_lvl = heading_spans[0].1;
        report.scanned_with_outline_lvl += 1;

        let eff_sid = p.style.as_deref().or_else(|| {
            styles_cat
                .as_ref()
                .and_then(|c| c.default_paragraph_style_id.as_deref())
        });
        let style_eff = styles_cat
            .as_ref()
            .zip(eff_sid)
            .map(|(cat, sid)| cat.resolve(sid));
        let style_is_heading = eff_sid.is_some_and(|sid| {
            styles_cat
                .as_ref()
                .map(|c| c.is_heading_style(sid))
                .unwrap_or_else(|| crate::stats::infer_heading_level_from_name(sid).is_some())
        });

        let trimmed = p.final_text.trim();
        let is_caption = crate::lint::is_standalone_caption_text(trimmed)
            || eff_sid.is_some_and(|sid| {
                let low = sid.trim().to_ascii_lowercase();
                low.contains("caption") || low.contains("图题") || low.contains("表题")
            })
            || style_eff
                .as_ref()
                .and_then(|s| s.name.as_deref())
                .is_some_and(|n| {
                    let low = n.trim().to_ascii_lowercase();
                    low.contains("caption") || low.contains("图题") || low.contains("表题")
                });
        let is_bib = bib_field_paras.contains(&p.index)
            || eff_sid.is_some_and(crate::lint::is_reference_or_bibliography_style_name)
            || style_eff
                .as_ref()
                .and_then(|s| s.name.as_deref())
                .is_some_and(crate::lint::is_reference_or_bibliography_style_name)
            || crate::lint::is_standalone_reference_entry(trimmed, para_xml);

        let reason: Option<&'static str> = if is_caption {
            Some("figure/table caption carries stray <w:outlineLvl>")
        } else if is_bib {
            Some("bibliography/reference entry carries stray <w:outlineLvl>")
        } else if style_is_heading {
            None
        } else if trimmed.is_empty() {
            Some("empty non-heading paragraph carries stray <w:outlineLvl>")
        } else if crate::lint::is_list_fragment_text(trimmed) {
            Some("list-like fragment carries stray <w:outlineLvl>")
        } else if !p.in_table && crate::lint::is_explicit_numbered_heading_text(trimmed) {
            None
        } else if trimmed.chars().count() > 80
            || trimmed.split_whitespace().count() > 12
            || trimmed.contains(". ")
            || trimmed.contains('。')
            || trimmed.ends_with(['.', '。', '!', '！', '?', '？', ';', '；', ',', '，'])
        {
            Some("body prose / long multi-sentence paragraph carries stray <w:outlineLvl>")
        } else {
            Some("non-heading paragraph carries stray <w:outlineLvl>")
        };

        if let Some(reason_str) = reason {
            for (sp, _) in heading_spans {
                patches.delete(sp);
            }
            report.cleaned_count += 1;
            report.para_indices.push(p.index);
            report.cleaned.push(CleanedOutlinePara {
                para_idx: p.index,
                outline_lvl: first_lvl,
                style: p.style.clone(),
                reason: reason_str.to_string(),
                preview: trimmed.chars().take(100).collect(),
            });
        } else {
            report.preserved_heading_count += 1;
        }
    }

    if patches.is_empty() {
        return Ok((doc_xml.to_string(), report));
    }

    let updated = patches.apply(doc_xml)?;
    wordx_span::verify_well_formed_xml(&updated)?;
    Ok((updated, report))
}

/// Surgically updates `<w:sectPr>` page size, orientation, margins, and line numbering.
pub fn format_page(
    doc_xml: &str,
    spec: &PageLayoutSpec,
) -> Result<(String, FormatReport), ReviewError> {
    format_page_with_track(doc_xml, spec, None)
}

/// Surgically updates `<w:sectPr>` page layout with optional `<w:sectPrChange>`
/// Track Changes emission when `track` is `Some`.
pub fn format_page_with_track(
    doc_xml: &str,
    spec: &PageLayoutSpec,
    track: Option<&FormatTrackOptions>,
) -> Result<(String, FormatReport), ReviewError> {
    let mut tracker = track.map(|t| t.builder_for_doc(doc_xml));
    format_page_with_tracker(doc_xml, spec, tracker.as_mut())
}

pub(crate) fn format_page_with_tracker(
    doc_xml: &str,
    spec: &PageLayoutSpec,
    mut tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(String, FormatReport), ReviewError> {
    let spans = find_sect_pr_spans(doc_xml)?;
    if spans.is_empty() {
        return Err(ReviewError::Edit(
            "no <w:sectPr> section properties found in word/document.xml".to_string(),
        ));
    }

    let mut patches = PatchSet::new();
    let mut updated_sections = 0usize;
    for sp in &spans {
        let existing = sp.slice(doc_xml);
        let (new_sect, changed) =
            patch_sect_pr_xml_with_track(existing, spec, tracker.as_deref_mut())?;
        if tracker.is_none() || changed {
            patches.replace(*sp, new_sect);
            updated_sections += 1;
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };
    Ok((
        updated,
        FormatReport {
            action: "format_page".to_string(),
            items_updated: updated_sections,
        },
    ))
}

pub(crate) fn patch_sect_pr_xml_with_track(
    existing_sect: &str,
    spec: &PageLayoutSpec,
    tracker: Option<&mut TrackChangeBuilder>,
) -> Result<(String, bool), ReviewError> {
    let (open_tag, mut children) = parse_direct_children(existing_sect, "w:sectPr")?;
    let prior_raw: Vec<(String, String)> = children
        .iter()
        .map(|c| (c.name.clone(), c.raw_xml.clone()))
        .collect();

    if spec.paper.is_some() || spec.orientation.is_some() {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:pgSz")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();

        let (mut w, mut h) = if let Some(paper) = spec.paper {
            paper.dimensions_twips()
        } else {
            let cur_w = attrs
                .iter()
                .find(|(k, _)| k == "w:w")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(11906);
            let cur_h = attrs
                .iter()
                .find(|(k, _)| k == "w:h")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(16838);
            (cur_w.min(cur_h), cur_w.max(cur_h))
        };

        let target_orient = spec.orientation.unwrap_or_else(|| {
            if attrs
                .iter()
                .any(|(k, v)| k == "w:orient" && v == "landscape")
            {
                OrientationKind::Landscape
            } else {
                OrientationKind::Portrait
            }
        });

        match target_orient {
            OrientationKind::Landscape => {
                if w < h {
                    std::mem::swap(&mut w, &mut h);
                }
                upsert_attr(&mut attrs, "w:orient", "landscape");
            }
            OrientationKind::Portrait => {
                if w > h {
                    std::mem::swap(&mut w, &mut h);
                }
                attrs.retain(|(k, _)| k != "w:orient");
            }
        }
        upsert_attr(&mut attrs, "w:w", &w.to_string());
        upsert_attr(&mut attrs, "w:h", &h.to_string());
        upsert_ranked_elem(&mut children, "w:pgSz", attrs, sect_rank);
    }

    if spec.margin_top.is_some()
        || spec.margin_bottom.is_some()
        || spec.margin_left.is_some()
        || spec.margin_right.is_some()
        || spec.margin_gutter.is_some()
    {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:pgMar")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();
        if let Some(t) = spec.margin_top {
            upsert_attr(&mut attrs, "w:top", &t.to_string());
        }
        if let Some(b) = spec.margin_bottom {
            upsert_attr(&mut attrs, "w:bottom", &b.to_string());
        }
        if let Some(l) = spec.margin_left {
            upsert_attr(&mut attrs, "w:left", &l.to_string());
        }
        if let Some(r) = spec.margin_right {
            upsert_attr(&mut attrs, "w:right", &r.to_string());
        }
        if let Some(g) = spec.margin_gutter {
            upsert_attr(&mut attrs, "w:gutter", &g.to_string());
        }
        upsert_ranked_elem(&mut children, "w:pgMar", attrs, sect_rank);
    }

    if let Some(ln) = spec.line_numbers {
        match ln {
            LineNumberMode::None => children.retain(|c| c.name != "w:lnNumType"),
            LineNumberMode::Continuous | LineNumberMode::Page | LineNumberMode::Section => {
                let restart = match ln {
                    LineNumberMode::Continuous => "continuous",
                    LineNumberMode::Page => "newPage",
                    LineNumberMode::Section => "newSection",
                    LineNumberMode::None => unreachable!(),
                };
                let mut attrs = children
                    .iter()
                    .find(|c| c.name == "w:lnNumType")
                    .map(|c| c.attrs.clone())
                    .unwrap_or_default();
                upsert_attr(&mut attrs, "w:countBy", "1");
                upsert_attr(&mut attrs, "w:restart", restart);
                upsert_ranked_elem(&mut children, "w:lnNumType", attrs, sect_rank);
            }
        }
    }

    if spec.columns.is_some() || spec.col_space_twips.is_some() || spec.col_sep.is_some() {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:cols")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();

        if let Some(cols) = spec.columns {
            if cols == 0 {
                return Err(ReviewError::Edit(
                    "columns must be greater than zero".to_string(),
                ));
            }
            upsert_attr(&mut attrs, "w:num", &cols.to_string());
        }
        if let Some(space) = spec.col_space_twips {
            upsert_attr(&mut attrs, "w:space", &space.to_string());
        } else if spec.columns.is_some_and(|c| c > 1) && !attrs.iter().any(|(k, _)| k == "w:space")
        {
            // Default 0.5 in (720 twips) inter-column gutter when adding multi-column layout.
            upsert_attr(&mut attrs, "w:space", "720");
        }
        if let Some(sep) = spec.col_sep {
            if sep {
                upsert_attr(&mut attrs, "w:sep", "1");
            } else {
                attrs.retain(|(k, _)| k != "w:sep");
            }
        }
        upsert_ranked_elem(&mut children, "w:cols", attrs, sect_rank);
    }

    if spec.doc_grid.is_some() || spec.lines_per_page.is_some() || spec.chars_per_line.is_some() {
        let mut pg_w = 11906u32;
        let mut pg_h = 16838u32;
        if let Some(pg_sz) = children.iter().find(|c| c.name == "w:pgSz") {
            for (k, v) in &pg_sz.attrs {
                match k.as_str() {
                    "w:w" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            pg_w = parsed;
                        }
                    }
                    "w:h" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            pg_h = parsed;
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut mar_top = 1440u32;
        let mut mar_bottom = 1440u32;
        let mut mar_left = 1440u32;
        let mut mar_right = 1440u32;
        let mut mar_gutter = 0u32;
        if let Some(pg_mar) = children.iter().find(|c| c.name == "w:pgMar") {
            for (k, v) in &pg_mar.attrs {
                match k.as_str() {
                    "w:top" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            mar_top = parsed;
                        }
                    }
                    "w:bottom" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            mar_bottom = parsed;
                        }
                    }
                    "w:left" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            mar_left = parsed;
                        }
                    }
                    "w:right" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            mar_right = parsed;
                        }
                    }
                    "w:gutter" => {
                        if let Ok(parsed) = v.parse::<u32>() {
                            mar_gutter = parsed;
                        }
                    }
                    _ => {}
                }
            }
        }

        let line_pitch = if let Some(lines) = spec.lines_per_page {
            if lines == 0 {
                return Err(ReviewError::Edit(
                    "lines_per_page must be greater than zero".to_string(),
                ));
            }
            let usable_h = pg_h.saturating_sub(mar_top.saturating_add(mar_bottom));
            if usable_h == 0 {
                return Err(ReviewError::Edit(
                    "usable page height is zero; check page size and top/bottom margins"
                        .to_string(),
                ));
            }
            Some(((usable_h as f64) / (lines as f64)).round().max(1.0) as u32)
        } else {
            None
        };

        let char_space = if let Some(chars) = spec.chars_per_line {
            if chars == 0 {
                return Err(ReviewError::Edit(
                    "chars_per_line must be greater than zero".to_string(),
                ));
            }
            let usable_w = pg_w.saturating_sub(
                mar_left
                    .saturating_add(mar_right)
                    .saturating_add(mar_gutter),
            );
            if usable_w == 0 {
                return Err(ReviewError::Edit(
                    "usable page width is zero; check page size and left/right margins".to_string(),
                ));
            }
            let pitch_pt = (usable_w as f64) / 20.0 / (chars as f64);
            Some(((pitch_pt - 10.5) * 4096.0).round() as i32)
        } else {
            None
        };

        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:docGrid")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();

        if let Some(grid) = spec.doc_grid {
            if grid == DocGridKind::Default && line_pitch.is_none() && char_space.is_none() {
                attrs.retain(|(k, _)| k == "w:type");
            }
            upsert_attr(&mut attrs, "w:type", grid.as_w_val());
        } else {
            let cur_type = attrs
                .iter()
                .find(|(k, _)| k == "w:type")
                .map(|(_, v)| v.as_str());
            if char_space.is_some() && matches!(cur_type, None | Some("default") | Some("lines")) {
                upsert_attr(&mut attrs, "w:type", DocGridKind::LinesAndChars.as_w_val());
            } else if line_pitch.is_some() && matches!(cur_type, None | Some("default")) {
                upsert_attr(&mut attrs, "w:type", DocGridKind::Lines.as_w_val());
            }
        }

        if let Some(lp) = line_pitch {
            upsert_attr(&mut attrs, "w:linePitch", &lp.to_string());
        }
        if let Some(cs) = char_space {
            upsert_attr(&mut attrs, "w:charSpace", &cs.to_string());
        }
        upsert_ranked_elem(&mut children, "w:docGrid", attrs, sect_rank);
    }

    let changed = prop_children_changed(
        PropChangeKind::SectPr,
        prior_raw.iter().map(|(n, r)| (n.as_str(), r.as_str())),
        children
            .iter()
            .map(|c| (c.name.as_str(), c.raw_xml.as_str())),
    );
    if changed && let Some(tb) = tracker {
        let change_xml = tb.build_prop_change_from_raw_children(PropChangeKind::SectPr, &prior_raw);
        upsert_ranked_raw_elem(&mut children, "w:sectPrChange", change_xml, sect_rank);
    }

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    Ok((format!("{open_tag}{inner}</w:sectPr>"), changed))
}

/// Applies an opinionated, lossless academic typography preset.
pub fn format_preset(
    doc_xml: &str,
    preset: FormatPreset,
) -> Result<(String, FormatReport), ReviewError> {
    format_preset_with_track(doc_xml, preset, None)
}

/// Applies an opinionated, lossless academic typography preset with optional
/// Track Changes property-revision emission (`<w:rPrChange>`, `<w:pPrChange>`,
/// `<w:sectPrChange>`) when `track` is `Some`.
pub fn format_preset_with_track(
    doc_xml: &str,
    preset: FormatPreset,
    track: Option<&FormatTrackOptions>,
) -> Result<(String, FormatReport), ReviewError> {
    let (text_spec, para_spec, page_spec) = match preset {
        FormatPreset::NatureManuscript => (
            TextFormatSpec {
                font: Some("Times New Roman".to_string()),
                east_asia: Some("宋体".to_string()),
                size_pt: Some(12.0),
                color: Some("000000".to_string()),
                ..Default::default()
            },
            ParaFormatSpec {
                line_spacing: Some(LineSpacingSpec::Multiple(2.0)),
                first_line: Some(IndentSpec::Chars(2.0)),
                ..Default::default()
            },
            PageLayoutSpec {
                paper: Some(PaperKind::A4),
                margin_top: Some(1440),
                margin_bottom: Some(1440),
                margin_left: Some(1440),
                margin_right: Some(1440),
                line_numbers: Some(LineNumberMode::Continuous),
                ..Default::default()
            },
        ),
        FormatPreset::NatureCoverLetter => (
            TextFormatSpec {
                font: Some("Times New Roman".to_string()),
                east_asia: Some("宋体".to_string()),
                size_pt: Some(10.5),
                color: Some("000000".to_string()),
                ..Default::default()
            },
            ParaFormatSpec {
                line_spacing: Some(LineSpacingSpec::Multiple(1.0)),
                space_after_pt: Some(4.0),
                ..Default::default()
            },
            PageLayoutSpec {
                paper: Some(PaperKind::A4),
                margin_top: Some(864),
                margin_bottom: Some(864),
                margin_left: Some(864),
                margin_right: Some(864),
                line_numbers: Some(LineNumberMode::None),
                ..Default::default()
            },
        ),
        FormatPreset::CnThesis => (
            TextFormatSpec {
                font: Some("Times New Roman".to_string()),
                east_asia: Some("宋体".to_string()),
                size_pt: Some(12.0),
                color: Some("000000".to_string()),
                ..Default::default()
            },
            ParaFormatSpec {
                align: Some(AlignKind::Both),
                line_spacing: Some(LineSpacingSpec::ExactPt(20.0)),
                first_line: Some(IndentSpec::Chars(2.0)),
                ..Default::default()
            },
            PageLayoutSpec {
                paper: Some(PaperKind::A4),
                margin_top: Some(1440),
                margin_bottom: Some(1440),
                margin_left: Some(1440),
                margin_right: Some(1440),
                ..Default::default()
            },
        ),
    };

    let mut tracker = track.map(|t| t.builder_for_doc(doc_xml));
    let idx1 = DocumentIndex::parse(doc_xml)?;
    let scope = ParaScope::All {
        include_tables: false,
    };
    let (d1, r1) = format_text_with_tracker(doc_xml, &idx1, &scope, &text_spec, tracker.as_mut())?;
    let idx2 = DocumentIndex::parse(&d1)?;
    let (d2, r2) = format_para_with_clear_tabs_tracker(
        &d1,
        &idx2,
        &scope,
        &para_spec,
        false,
        tracker.as_mut(),
    )?;
    let (d3, r3) = format_page_with_tracker(&d2, &page_spec, tracker.as_mut())?;

    Ok((
        d3,
        FormatReport {
            action: "format_preset".to_string(),
            items_updated: r1.items_updated + r2.items_updated + r3.items_updated,
        },
    ))
}

/// Normalizes OMML math runs and `<m:ctrlPr>` fonts (default `"Cambria Math"`),
/// `<m:sty>`, and optional ASCII `-` -> Unicode `−` (U+2212) via `PatchSet` across
/// the whole document, populating `patched_paras`.
pub fn format_math(
    doc_xml: &str,
    opts: &MathFormatOptions,
) -> Result<(String, MathFormatReport), ReviewError> {
    format_math_in_scope(doc_xml, None, None, opts)
}

/// Normalizes OMML math runs and `<m:ctrlPr>` within `scope` (or all indexed paragraphs,
/// including table cells and textboxes, when `scope` is `None`), always populating
/// `MathFormatReport::patched_paras`.
pub fn format_math_in_scope(
    xml: &str,
    styles_xml: Option<&str>,
    scope: Option<&ParaScope>,
    opts: &MathFormatOptions,
) -> Result<(String, MathFormatReport), ReviewError> {
    let index = DocumentIndex::parse(xml)?;
    let target_indices: Vec<usize> = match scope {
        None => index.paragraphs.iter().map(|p| p.index).collect(),
        Some(ParaScope::Style(st)) => {
            let resolved_st = styles_xml
                .and_then(|sx| crate::styles::resolve_style_id(sx, st))
                .unwrap_or_else(|| st.clone());
            resolve_scope(&index, &ParaScope::Style(resolved_st))?
        }
        Some(s) => resolve_scope(&index, s)?,
    };
    let target_spans: Vec<(usize, ByteSpan)> = target_indices
        .into_iter()
        .filter_map(|p_idx| index.paragraphs.get(p_idx).map(|p| (p.index, p.span)))
        .collect();
    normalize_omml_xml_in_spans(xml, opts, Some(&target_spans))
        .map_err(|e| ReviewError::Xml(e.to_string()))
}

/// Relationship entry for an embedded font slot (`embedRegular`, `embedBold`, `embedItalic`, `embedBoldItalic`)
/// inside `word/fontTable.xml` resolved against `word/_rels/fontTable.xml.rels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedFontRef {
    pub variant: String,
    pub rel_id: String,
    pub font_key: Option<String>,
    pub subsetted: bool,
    pub target: Option<String>,
    pub present_in_package: bool,
    pub path_escape: bool,
}

/// Font entry declared inside `word/fontTable.xml` correlated with document/style usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontTableEntry {
    pub name: String,
    pub alt_name: Option<String>,
    pub charset: Option<String>,
    pub family: Option<String>,
    pub pitch: Option<String>,
    pub embeds: Vec<EmbeddedFontRef>,
    pub is_embedded: bool,
    pub used_in_document: bool,
    pub used_in_styles: bool,
}

/// Complete audit report over `word/fontTable.xml`, `word/_rels/fontTable.xml.rels`,
/// `word/document.xml`, and `word/styles.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontTableAuditReport {
    pub has_font_table: bool,
    pub declared_fonts: Vec<FontTableEntry>,
    pub used_fonts: Vec<String>,
    pub embedded_fonts: Vec<String>,
    pub unembedded_non_standard_fonts: Vec<String>,
    pub broken_embeds: Vec<String>,
}

/// Returns true for common cross-platform academic/system fonts that do not require
/// embedded `.odttf` payloads under `LintProfile::Submission` (`FONT002`).
pub fn is_safe_standard_font(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "times new roman"
            | "arial"
            | "calibri"
            | "calibri light"
            | "cambria"
            | "cambria math"
            | "symbol"
            | "simsun"
            | "宋体"
            | "nsimsun"
            | "新宋体"
            | "simhei"
            | "黑体"
            | "kaiti"
            | "楷体"
            | "fangsong"
            | "仿宋"
            | "microsoft yahei"
            | "微软雅黑"
            | "helvetica"
            | "georgia"
            | "courier new"
            | "wingdings"
    ) || lower.starts_with("dejavu")
        || lower.starts_with("liberation")
        || lower.starts_with("noto")
}

fn parse_font_rels_targets(
    rels_xml: &str,
) -> Result<BTreeMap<String, (String, bool)>, ReviewError> {
    let mut map = BTreeMap::new();
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qn = e.name();
                if wordx_span::xml_local_name(qn.as_ref()) != "Relationship" {
                    continue;
                }
                let mut id = None;
                let mut target = None;
                let mut target_mode = None;
                for attr in e.attributes().flatten() {
                    let k = wordx_span::xml_local_name(attr.key.as_ref());
                    let v = wordx_span::decode_attr_value(&attr)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    match k {
                        "Id" => id = Some(v),
                        "Target" => target = Some(v),
                        "TargetMode" => target_mode = Some(v),
                        _ => {}
                    }
                }
                if let (Some(id), Some(raw_target)) = (id, target) {
                    let clean_raw = raw_target.replace('\\', "/");
                    let is_external = target_mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                        || clean_raw.contains(':');
                    let resolved = resolve_rel_target("word/fontTable.xml", &clean_raw);
                    let escapes = is_external
                        || clean_raw.starts_with('/')
                        || clean_raw.split('/').any(|seg| seg == "..")
                            && !resolved.starts_with("word/")
                        || !resolved.starts_with("word/");
                    map.insert(id, (resolved, escapes));
                }
            }
            _ => {}
        }
    }
    Ok(map)
}

fn collect_used_rfonts(xml: &str) -> Result<BTreeSet<String>, ReviewError> {
    let mut used = BTreeSet::new();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut pr_change_depth = 0usize;

    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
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
                let ln = wordx_span::xml_local_name(qn.as_ref());
                if matches!(ln, "rPrChange" | "pPrChange") {
                    pr_change_depth += 1;
                    continue;
                }
                if pr_change_depth == 0 && ln == "rFonts" {
                    for attr in e.attributes().flatten() {
                        if matches!(
                            attr.key.as_ref(),
                            "w:ascii" | "w:hAnsi" | "w:eastAsia" | "w:cs"
                        ) {
                            let decoded = wordx_span::decode_attr_value(&attr)
                                .map(|c| c.into_owned())
                                .unwrap_or_else(|_| attr.value.to_string());
                            let val = decoded.trim();
                            if !val.is_empty() {
                                used.insert(val.to_string());
                            }
                        }
                    }
                }
            }
            Event::Empty(ref e) if fallback_depth == 0 && pr_change_depth == 0 => {
                let qn = e.name();
                if wordx_span::xml_local_name(qn.as_ref()) == "rFonts" {
                    for attr in e.attributes().flatten() {
                        if matches!(
                            attr.key.as_ref(),
                            "w:ascii" | "w:hAnsi" | "w:eastAsia" | "w:cs"
                        ) {
                            let decoded = wordx_span::decode_attr_value(&attr)
                                .map(|c| c.into_owned())
                                .unwrap_or_else(|_| attr.value.to_string());
                            let val = decoded.trim();
                            if !val.is_empty() {
                                used.insert(val.to_string());
                            }
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0
                    && matches!(
                        wordx_span::xml_local_name(qn.as_ref()),
                        "rPrChange" | "pPrChange"
                    )
                {
                    pr_change_depth = pr_change_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
    Ok(used)
}

/// Parses `word/fontTable.xml` + `word/_rels/fontTable.xml.rels` and cross-checks
/// embedded font parts against `package_parts` and fonts used in `doc_xml` / `styles_xml`.
pub fn audit_font_table(
    font_table_xml: Option<&str>,
    font_table_rels_xml: Option<&str>,
    doc_xml: &str,
    styles_xml: Option<&str>,
    package_parts: &[String],
) -> Result<FontTableAuditReport, ReviewError> {
    crate::lint::record_doc_xml_scan();
    let doc_used = collect_used_rfonts(doc_xml)?;
    let styles_used = match styles_xml {
        Some(s) => {
            crate::lint::record_styles_xml_scan();
            collect_used_rfonts(s)?
        }
        None => BTreeSet::new(),
    };
    audit_font_table_with_used_rfonts(
        font_table_xml,
        font_table_rels_xml,
        &doc_used,
        &styles_used,
        package_parts,
    )
}

pub(crate) fn audit_font_table_with_used_rfonts(
    font_table_xml: Option<&str>,
    font_table_rels_xml: Option<&str>,
    doc_used: &BTreeSet<String>,
    styles_used: &BTreeSet<String>,
    package_parts: &[String],
) -> Result<FontTableAuditReport, ReviewError> {
    let norm_parts: BTreeSet<String> = package_parts
        .iter()
        .map(|p| p.replace('\\', "/").trim_start_matches('/').to_string())
        .collect();
    let rels_map = match font_table_rels_xml {
        Some(xml) => parse_font_rels_targets(xml)?,
        None => BTreeMap::new(),
    };

    let mut used_all: BTreeSet<String> = doc_used.clone();
    used_all.extend(styles_used.iter().cloned());

    let mut declared_fonts = Vec::new();
    let mut embedded_set = BTreeSet::new();
    let mut broken_embeds = Vec::new();

    if let Some(ft_xml) = font_table_xml {
        let mut reader = Reader::from_str(ft_xml);
        reader.config_mut().trim_text(false);

        let mut cur_font: Option<FontTableEntry> = None;
        loop {
            let ev = reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?;
            let (e, is_empty_tag) = match ev {
                Event::Eof => break,
                Event::Start(e) => (e, false),
                Event::Empty(e) => (e, true),
                Event::End(ref e) => {
                    let qn = e.name();
                    if wordx_span::xml_local_name(qn.as_ref()) == "font"
                        && let Some(entry) = cur_font.take()
                    {
                        declared_fonts.push(entry);
                    }
                    continue;
                }
                _ => continue,
            };
            let qn = e.name();
            let ln = wordx_span::xml_local_name(qn.as_ref());
            if ln == "font" && cur_font.is_none() {
                let mut font_name = String::new();
                for attr in e.attributes().flatten() {
                    if wordx_span::xml_local_name(attr.key.as_ref()) == "name" {
                        font_name = wordx_span::decode_attr_value(&attr)
                            .map(|c| c.trim().to_string())
                            .unwrap_or_else(|_| attr.value.trim().to_string());
                    }
                }
                if !font_name.is_empty() {
                    let used_in_document =
                        doc_used.iter().any(|u| u.eq_ignore_ascii_case(&font_name));
                    let used_in_styles = styles_used
                        .iter()
                        .any(|u| u.eq_ignore_ascii_case(&font_name));
                    let entry = FontTableEntry {
                        name: font_name,
                        alt_name: None,
                        charset: None,
                        family: None,
                        pitch: None,
                        embeds: Vec::new(),
                        is_embedded: false,
                        used_in_document,
                        used_in_styles,
                    };
                    if is_empty_tag {
                        declared_fonts.push(entry);
                    } else {
                        cur_font = Some(entry);
                    }
                }
            } else if let Some(ref mut entry) = cur_font {
                match ln {
                    "altName" => {
                        for attr in e.attributes().flatten() {
                            if wordx_span::xml_local_name(attr.key.as_ref()) == "val" {
                                entry.alt_name = Some(
                                    wordx_span::decode_attr_value(&attr)
                                        .map(|c| c.trim().to_string())
                                        .unwrap_or_else(|_| attr.value.trim().to_string()),
                                );
                            }
                        }
                    }
                    "charset" => {
                        for attr in e.attributes().flatten() {
                            if wordx_span::xml_local_name(attr.key.as_ref()) == "val" {
                                entry.charset = Some(
                                    wordx_span::decode_attr_value(&attr)
                                        .map(|c| c.trim().to_string())
                                        .unwrap_or_else(|_| attr.value.trim().to_string()),
                                );
                            }
                        }
                    }
                    "family" => {
                        for attr in e.attributes().flatten() {
                            if wordx_span::xml_local_name(attr.key.as_ref()) == "val" {
                                entry.family = Some(
                                    wordx_span::decode_attr_value(&attr)
                                        .map(|c| c.trim().to_string())
                                        .unwrap_or_else(|_| attr.value.trim().to_string()),
                                );
                            }
                        }
                    }
                    "pitch" => {
                        for attr in e.attributes().flatten() {
                            if wordx_span::xml_local_name(attr.key.as_ref()) == "val" {
                                entry.pitch = Some(
                                    wordx_span::decode_attr_value(&attr)
                                        .map(|c| c.trim().to_string())
                                        .unwrap_or_else(|_| attr.value.trim().to_string()),
                                );
                            }
                        }
                    }
                    "embedRegular" | "embedBold" | "embedItalic" | "embedBoldItalic" => {
                        let variant = match ln {
                            "embedRegular" => "regular",
                            "embedBold" => "bold",
                            "embedItalic" => "italic",
                            _ => "boldItalic",
                        };
                        let mut rel_id = String::new();
                        let mut font_key = None;
                        let mut subsetted = false;
                        for attr in e.attributes().flatten() {
                            let ak = attr.key.as_ref();
                            let aln = wordx_span::xml_local_name(ak);
                            let decoded = wordx_span::decode_attr_value(&attr)
                                .map(|c| c.trim().to_string())
                                .unwrap_or_else(|_| attr.value.trim().to_string());
                            if ak == "r:id" || aln == "id" {
                                rel_id = decoded;
                            } else if aln == "fontKey" {
                                font_key = Some(decoded);
                            } else if aln == "subsetted" {
                                subsetted = decoded == "1" || decoded.eq_ignore_ascii_case("true");
                            }
                        }
                        let (target, path_escape, present_in_package) =
                            if let Some((resolved, esc)) = rels_map.get(&rel_id) {
                                let present = !esc && norm_parts.contains(resolved);
                                (Some(resolved.clone()), *esc, present)
                            } else {
                                (None, false, false)
                            };
                        if !present_in_package || path_escape {
                            broken_embeds.push(format!(
                                "{} ({}, r:id={}, target={:?})",
                                entry.name, variant, rel_id, target
                            ));
                        }
                        entry.is_embedded = true;
                        embedded_set.insert(entry.name.to_ascii_lowercase());
                        entry.embeds.push(EmbeddedFontRef {
                            variant: variant.to_string(),
                            rel_id,
                            font_key,
                            subsetted,
                            target,
                            present_in_package,
                            path_escape,
                        });
                    }
                    _ => {}
                }
            }
        }
        if let Some(entry) = cur_font.take() {
            declared_fonts.push(entry);
        }
    }

    let embedded_fonts: Vec<String> = declared_fonts
        .iter()
        .filter(|e| e.is_embedded)
        .map(|e| e.name.clone())
        .collect();
    let unembedded_non_standard_fonts: Vec<String> = used_all
        .iter()
        .filter(|f| !is_safe_standard_font(f) && !embedded_set.contains(&f.to_ascii_lowercase()))
        .cloned()
        .collect();

    Ok(FontTableAuditReport {
        has_font_table: font_table_xml.is_some(),
        declared_fonts,
        used_fonts: used_all.into_iter().collect(),
        embedded_fonts,
        unembedded_non_standard_fonts,
        broken_embeds,
    })
}

fn render_start_tag(name: &str, attrs: &[(String, String)]) -> String {
    let mut s = format!("<{name}");
    for (k, v) in attrs {
        s.push(' ');
        s.push_str(k);
        s.push_str(r#"=""#);
        s.push_str(&escape_xml_attr(v));
        s.push('"');
    }
    s.push('>');
    s
}

/// Summary returned by [`replace_font_in_xml`] and [`replace_font_in_font_table`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceFontReport {
    /// Number of XML elements updated (`<w:rFonts>` in story/style parts, or `<w:font>` renamed/deduplicated in `word/fontTable.xml`).
    pub replacements: usize,
    /// Number of individual font attributes (`w:ascii`, `w:hAnsi`, `w:eastAsia`, `w:cs`, or `w:name`) rewritten.
    pub attrs_updated: usize,
    /// Number of redundant `<w:font>` elements deleted from `word/fontTable.xml` because `to` already existed.
    pub fonts_removed_duplicate: usize,
    pub from: String,
    pub to: String,
}

/// Surgically renames exact matching font values on `<w:rFonts>` attributes
/// (`w:ascii`, `w:hAnsi`, `w:eastAsia`, `w:cs`) inside an OOXML part via [`PatchSet`],
/// leaving XML comments, Zotero fields, unrelated attributes, and the root tag untouched.
pub fn replace_font_in_xml(
    xml: &str,
    from: &str,
    to: &str,
) -> Result<(String, ReplaceFontReport), ReviewError> {
    if from.trim().is_empty() {
        return Err(ReviewError::Edit(
            "source font name 'from' cannot be empty".to_string(),
        ));
    }
    if to.trim().is_empty() {
        return Err(ReviewError::Edit(
            "target font name 'to' cannot be empty".to_string(),
        ));
    }
    if from == to {
        return Ok((
            xml.to_string(),
            ReplaceFontReport {
                replacements: 0,
                attrs_updated: 0,
                fonts_removed_duplicate: 0,
                from: from.to_string(),
                to: to.to_string(),
            },
        ));
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut replacements = 0usize;
    let mut attrs_updated = 0usize;
    let mut fallback_depth = 0usize;
    let mut pr_change_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        let (e, is_empty) = match ev {
            Event::Eof => break,
            Event::Start(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(
                    wordx_span::xml_local_name(qn.as_ref()),
                    "rPrChange" | "pPrChange"
                ) {
                    pr_change_depth += 1;
                    continue;
                }
                if pr_change_depth > 0 {
                    continue;
                }
                (e, false)
            }
            Event::Empty(e) => {
                if fallback_depth > 0 || pr_change_depth > 0 {
                    continue;
                }
                (e, true)
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0
                    && matches!(
                        wordx_span::xml_local_name(qn.as_ref()),
                        "rPrChange" | "pPrChange"
                    )
                {
                    pr_change_depth = pr_change_depth.saturating_sub(1);
                }
                continue;
            }
            _ => continue,
        };
        let qn = e.name();
        if wordx_span::xml_local_name(qn.as_ref()) != "rFonts" {
            continue;
        }

        let mut rebuilt_attrs: Vec<(String, String)> = Vec::new();
        let mut tag_hits = 0usize;
        let mut replaced_ascii = false;
        let mut replaced_hansi = false;
        let mut replaced_ea = false;
        let mut replaced_cs = false;
        for attr in e.attributes().flatten() {
            let k = attr.key.as_ref();
            let decoded = wordx_span::decode_attr_value(&attr)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            if matches!(k, "w:ascii" | "w:hAnsi" | "w:eastAsia" | "w:cs") && decoded == from {
                match k {
                    "w:ascii" => replaced_ascii = true,
                    "w:hAnsi" => replaced_hansi = true,
                    "w:eastAsia" => replaced_ea = true,
                    "w:cs" => replaced_cs = true,
                    _ => {}
                }
                rebuilt_attrs.push((k.to_string(), to.to_string()));
                tag_hits += 1;
            } else {
                rebuilt_attrs.push((k.to_string(), decoded));
            }
        }

        if tag_hits > 0 {
            rebuilt_attrs.retain(|(k, _)| {
                !((replaced_ascii && k == "w:asciiTheme")
                    || (replaced_hansi && k == "w:hAnsiTheme")
                    || (replaced_ea && k == "w:eastAsiaTheme")
                    || (replaced_cs && (k == "w:cstheme" || k == "w:csTheme")))
            });
            let tag_name = qn.as_ref();
            let rebuilt = if is_empty {
                render_empty_tag(tag_name, &rebuilt_attrs)
            } else {
                render_start_tag(tag_name, &rebuilt_attrs)
            };
            patches.replace(
                ByteSpan {
                    start: ev_start,
                    end: ev_end,
                },
                rebuilt,
            );
            replacements += 1;
            attrs_updated += tag_hits;
        }
    }

    let updated = if patches.is_empty() {
        xml.to_string()
    } else {
        patches.apply(xml)?
    };

    Ok((
        updated,
        ReplaceFontReport {
            replacements,
            attrs_updated,
            fonts_removed_duplicate: 0,
            from: from.to_string(),
            to: to.to_string(),
        },
    ))
}

/// Surgically renames `<w:font w:name="from">` to `w:name="to"` in `word/fontTable.xml` via
/// [`PatchSet`], or deletes the redundant `<w:font w:name="from">...</w:font>` element if a
/// `<w:font w:name="to">` declaration already exists.
pub fn replace_font_in_font_table(
    ft_xml: &str,
    from: &str,
    to: &str,
) -> Result<(String, ReplaceFontReport), ReviewError> {
    if from.trim().is_empty() {
        return Err(ReviewError::Edit(
            "source font name 'from' cannot be empty".to_string(),
        ));
    }
    if to.trim().is_empty() {
        return Err(ReviewError::Edit(
            "target font name 'to' cannot be empty".to_string(),
        ));
    }
    if from == to {
        return Ok((
            ft_xml.to_string(),
            ReplaceFontReport {
                replacements: 0,
                attrs_updated: 0,
                fonts_removed_duplicate: 0,
                from: from.to_string(),
                to: to.to_string(),
            },
        ));
    }

    struct FontDeclSpan {
        name: String,
        tag_name: String,
        open_span: ByteSpan,
        full_span: ByteSpan,
        is_empty: bool,
        attrs: Vec<(String, String)>,
    }

    let mut reader = Reader::from_str(ft_xml);
    reader.config_mut().trim_text(false);
    let mut decls: Vec<FontDeclSpan> = Vec::new();
    let mut cur_font: Option<FontDeclSpan> = None;
    let mut font_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e)
                if cur_font.is_none()
                    && wordx_span::xml_local_name(e.name().as_ref()) == "font" =>
            {
                let mut attrs = Vec::new();
                let mut font_name = String::new();
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref().to_string();
                    let v = wordx_span::decode_attr_value(&attr)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    if wordx_span::xml_local_name(&k) == "name" {
                        font_name = v.clone();
                    }
                    attrs.push((k, v));
                }
                let span = ByteSpan {
                    start: ev_start,
                    end: ev_end,
                };
                decls.push(FontDeclSpan {
                    name: font_name,
                    tag_name: e.name().as_ref().to_string(),
                    open_span: span,
                    full_span: span,
                    is_empty: true,
                    attrs,
                });
            }
            Event::Start(ref e) => {
                if cur_font.is_none() && wordx_span::xml_local_name(e.name().as_ref()) == "font" {
                    let mut attrs = Vec::new();
                    let mut font_name = String::new();
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref().to_string();
                        let v = wordx_span::decode_attr_value(&attr)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        if wordx_span::xml_local_name(&k) == "name" {
                            font_name = v.clone();
                        }
                        attrs.push((k, v));
                    }
                    cur_font = Some(FontDeclSpan {
                        name: font_name,
                        tag_name: e.name().as_ref().to_string(),
                        open_span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        full_span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        is_empty: false,
                        attrs,
                    });
                    font_depth = 1;
                } else if cur_font.is_some() {
                    font_depth += 1;
                }
            }
            Event::End(_) if cur_font.is_some() => {
                font_depth = font_depth.saturating_sub(1);
                if font_depth == 0
                    && let Some(mut decl) = cur_font.take()
                {
                    decl.full_span.end = ev_end;
                    decls.push(decl);
                }
            }
            _ => {}
        }
    }

    let mut target_exists = decls.iter().any(|d| d.name.eq_ignore_ascii_case(to));
    let mut patches = PatchSet::new();
    let mut replacements = 0usize;
    let mut attrs_updated = 0usize;
    let mut fonts_removed_duplicate = 0usize;

    for decl in decls {
        if decl.name != from {
            continue;
        }
        if target_exists {
            patches.delete(decl.full_span);
            replacements += 1;
            fonts_removed_duplicate += 1;
        } else {
            let mut new_attrs = decl.attrs;
            for (k, v) in &mut new_attrs {
                if wordx_span::xml_local_name(k) == "name" {
                    *v = to.to_string();
                }
            }
            let rebuilt = if decl.is_empty {
                render_empty_tag(&decl.tag_name, &new_attrs)
            } else {
                render_start_tag(&decl.tag_name, &new_attrs)
            };
            patches.replace(decl.open_span, rebuilt);
            replacements += 1;
            attrs_updated += 1;
            target_exists = true;
        }
    }

    let updated = if patches.is_empty() {
        ft_xml.to_string()
    } else {
        patches.apply(ft_xml)?
    };

    Ok((
        updated,
        ReplaceFontReport {
            replacements,
            attrs_updated,
            fonts_removed_duplicate,
            from: from.to_string(),
            to: to.to_string(),
        },
    ))
}

/// Summary returned by [`clean_unused_fonts_in_font_table`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanUnusedFontsReport {
    pub removed_fonts: Vec<String>,
    pub kept_fonts: usize,
    pub removed_rels: usize,
}

fn collect_referenced_fonts_from_xml(
    xml: &str,
    out_lower: &mut BTreeSet<String>,
) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    loop {
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let e = match ev {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => e,
            _ => continue,
        };
        let qn = e.name();
        let ln = wordx_span::xml_local_name(qn.as_ref());
        match ln {
            "rFonts" => {
                for attr in e.attributes().flatten() {
                    if matches!(
                        attr.key.as_ref(),
                        "w:ascii" | "w:hAnsi" | "w:eastAsia" | "w:cs"
                    ) {
                        let decoded = wordx_span::decode_attr_value(&attr)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        let trimmed = decoded.trim();
                        if !trimmed.is_empty() {
                            out_lower.insert(trimmed.to_ascii_lowercase());
                        }
                    }
                }
            }
            "altName" => {
                for attr in e.attributes().flatten() {
                    if wordx_span::xml_local_name(attr.key.as_ref()) == "val" {
                        let decoded = wordx_span::decode_attr_value(&attr)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        let trimmed = decoded.trim();
                        if !trimmed.is_empty() {
                            out_lower.insert(trimmed.to_ascii_lowercase());
                        }
                    }
                }
            }
            "latin" | "ea" | "cs" | "font" => {
                for attr in e.attributes().flatten() {
                    if wordx_span::xml_local_name(attr.key.as_ref()) == "typeface" {
                        let decoded = wordx_span::decode_attr_value(&attr)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        let trimmed = decoded.trim();
                        if !trimmed.is_empty()
                            && !trimmed.starts_with("+mj-")
                            && !trimmed.starts_with("+mn-")
                        {
                            out_lower.insert(trimmed.to_ascii_lowercase());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

/// Removes unreferenced `<w:font>` entries from `word/fontTable.xml` via [`PatchSet`] and
/// prunes any orphaned embedded-font relationships from `word/_rels/fontTable.xml.rels`.
///
/// Fonts referenced in any part of `reference_xmls` (`w:rFonts` attributes, `<w:altName>`,
/// or DrawingML/theme `typeface` attributes) are preserved along with their embedded font
/// relationships. Returns byte-identical XML when no unused fonts are found.
pub fn clean_unused_fonts_in_font_table(
    ft_xml: &str,
    ft_rels_xml: Option<&str>,
    reference_xmls: &[&str],
) -> Result<(String, Option<String>, CleanUnusedFontsReport), ReviewError> {
    let mut referenced_lower: BTreeSet<String> = BTreeSet::new();
    for xml in reference_xmls {
        collect_referenced_fonts_from_xml(xml, &mut referenced_lower)?;
    }

    struct FontTableSpanEntry {
        name: String,
        span: ByteSpan,
        embed_rel_ids: Vec<String>,
    }

    let mut reader = Reader::from_str(ft_xml);
    reader.config_mut().trim_text(false);
    let mut entries: Vec<FontTableSpanEntry> = Vec::new();
    let mut cur_entry: Option<FontTableSpanEntry> = None;
    let mut font_depth = 0usize;

    let extract_embed_rid = |e: &quick_xml::events::BytesStart<'_>| -> Option<String> {
        for attr in e.attributes().flatten() {
            let ak = attr.key.as_ref();
            if ak == "r:id" || wordx_span::xml_local_name(ak) == "id" {
                let decoded = wordx_span::decode_attr_value(&attr)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string());
                let trimmed = decoded.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) => {
                let qn = e.name();
                let ln = wordx_span::xml_local_name(qn.as_ref());
                if cur_entry.is_none() && ln == "font" {
                    let mut font_name = String::new();
                    for attr in e.attributes().flatten() {
                        if wordx_span::xml_local_name(attr.key.as_ref()) == "name" {
                            font_name = wordx_span::decode_attr_value(&attr)
                                .map(|c| c.trim().to_string())
                                .unwrap_or_else(|_| attr.value.trim().to_string());
                        }
                    }
                    entries.push(FontTableSpanEntry {
                        name: font_name,
                        span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        embed_rel_ids: Vec::new(),
                    });
                } else if let Some(ref mut entry) = cur_entry
                    && matches!(
                        ln,
                        "embedRegular" | "embedBold" | "embedItalic" | "embedBoldItalic"
                    )
                    && let Some(rid) = extract_embed_rid(e)
                {
                    entry.embed_rel_ids.push(rid);
                }
            }
            Event::Start(ref e) => {
                let qn = e.name();
                let ln = wordx_span::xml_local_name(qn.as_ref());
                if cur_entry.is_none() && ln == "font" {
                    let mut font_name = String::new();
                    for attr in e.attributes().flatten() {
                        if wordx_span::xml_local_name(attr.key.as_ref()) == "name" {
                            font_name = wordx_span::decode_attr_value(&attr)
                                .map(|c| c.trim().to_string())
                                .unwrap_or_else(|_| attr.value.trim().to_string());
                        }
                    }
                    cur_entry = Some(FontTableSpanEntry {
                        name: font_name,
                        span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        embed_rel_ids: Vec::new(),
                    });
                    font_depth = 1;
                } else if let Some(ref mut entry) = cur_entry {
                    if matches!(
                        ln,
                        "embedRegular" | "embedBold" | "embedItalic" | "embedBoldItalic"
                    ) && let Some(rid) = extract_embed_rid(e)
                    {
                        entry.embed_rel_ids.push(rid);
                    }
                    font_depth += 1;
                }
            }
            Event::End(_) if cur_entry.is_some() => {
                font_depth = font_depth.saturating_sub(1);
                if font_depth == 0
                    && let Some(mut entry) = cur_entry.take()
                {
                    entry.span.end = ev_end;
                    entries.push(entry);
                }
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    let mut removed_fonts = Vec::new();
    let mut kept_fonts = 0usize;
    let mut kept_rel_ids: BTreeSet<String> = BTreeSet::new();
    let mut candidate_removed_rel_ids: BTreeSet<String> = BTreeSet::new();

    for entry in entries {
        let keep =
            entry.name.is_empty() || referenced_lower.contains(&entry.name.to_ascii_lowercase());
        if keep {
            kept_fonts += 1;
            for rid in entry.embed_rel_ids {
                kept_rel_ids.insert(rid);
            }
        } else {
            patches.delete(entry.span);
            removed_fonts.push(entry.name);
            for rid in entry.embed_rel_ids {
                candidate_removed_rel_ids.insert(rid);
            }
        }
    }

    let orphaned_rel_ids: BTreeSet<String> = candidate_removed_rel_ids
        .difference(&kept_rel_ids)
        .cloned()
        .collect();

    let updated_ft = if patches.is_empty() {
        ft_xml.to_string()
    } else {
        patches.apply(ft_xml)?
    };

    let (updated_rels, removed_rels) = match ft_rels_xml {
        Some(rels) if !orphaned_rel_ids.is_empty() => {
            let (pruned, cnt) =
                crate::sanitize::prune_unused_media_rels_in_xml(rels, &orphaned_rel_ids)?;
            (Some(pruned), cnt)
        }
        Some(rels) => (Some(rels.to_string()), 0),
        None => (None, 0),
    };

    Ok((
        updated_ft,
        updated_rels,
        CleanUnusedFontsReport {
            removed_fonts,
            kept_fonts,
            removed_rels,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn east_asian_para_controls_respect_ct_ppr_schema_order_and_inspect() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/><w:spacing w:line="360"/><w:ind w:firstLine="480"/><w:jc w:val="both"/><w:rPr><w:sz w:val="24"/></w:rPr></w:pPr><w:r><w:t>中文段落测试。</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:bottom="1440" w:left="1440" w:right="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (updated, rep) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                align: Some(AlignKind::parse("distribute").unwrap()),
                auto_space_cjk: Some(true),
                kinsoku: Some(false),
                overflow_punct: Some(true),
                bidi: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);

        let ppr_start = updated.find("<w:pPr>").unwrap();
        let ppr_end = updated.find("</w:pPr>").unwrap();
        let ppr = &updated[ppr_start..ppr_end];
        let pos = |tag: &str| ppr.find(tag).unwrap();
        assert!(pos("<w:pStyle") < pos("<w:kinsoku"));
        assert!(pos("<w:kinsoku") < pos("<w:overflowPunct"));
        assert!(pos("<w:overflowPunct") < pos("<w:autoSpaceDE"));
        assert!(pos("<w:autoSpaceDE") < pos("<w:autoSpaceDN"));
        assert!(pos("<w:autoSpaceDN") < pos("<w:bidi"));
        assert!(pos("<w:bidi") < pos("<w:spacing"));
        assert!(pos("<w:spacing") < pos("<w:ind"));
        assert!(pos("<w:ind") < pos("<w:jc"));
        assert!(pos("<w:jc") < pos("<w:rPr"));
        assert!(ppr.contains(r#"<w:jc w:val="distribute"/>"#));
        assert!(ppr.contains(r#"<w:kinsoku w:val="0"/>"#));
        assert!(ppr.contains(r#"<w:overflowPunct w:val="1"/>"#));
        assert!(ppr.contains(r#"<w:autoSpaceDE w:val="1"/>"#));
        assert!(ppr.contains(r#"<w:autoSpaceDN w:val="1"/>"#));
        assert!(ppr.contains(r#"<w:bidi w:val="0"/>"#));

        let idx2 = DocumentIndex::parse(&updated).unwrap();
        let insp = inspect_formatting(&updated, &idx2, None).unwrap();
        let p0 = &insp.paragraphs[0];
        assert_eq!(p0.align.as_deref(), Some("distribute"));
        assert_eq!(p0.auto_space_de, Some(true));
        assert_eq!(p0.auto_space_dn, Some(true));
        assert_eq!(p0.kinsoku, Some(false));
        assert_eq!(p0.overflow_punct, Some(true));
        assert_eq!(p0.bidi, Some(false));
    }

    #[test]
    fn doc_grid_calculates_line_pitch_and_char_space_in_ct_sectpr_order() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>版面网格测试。</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:bottom="1440" w:left="1440" w:right="1440"/><w:pgNumType w:fmt="decimal"/><w:cols w:space="425"/><w:sectPrChange w:id="9" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let (updated, rep) = format_page(
            doc,
            &PageLayoutSpec {
                doc_grid: Some(DocGridKind::parse("lines-and-chars").unwrap()),
                lines_per_page: Some(44),
                chars_per_line: Some(35),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);

        let sect_start = updated.find("<w:sectPr>").unwrap();
        let sect_end = updated.find("</w:sectPr>").unwrap();
        let sect = &updated[sect_start..sect_end];
        let pos = |tag: &str| sect.find(tag).unwrap();
        assert!(pos("<w:pgSz") < pos("<w:pgMar"));
        assert!(pos("<w:pgMar") < pos("<w:pgNumType"));
        assert!(pos("<w:pgNumType") < pos("<w:cols"));
        assert!(pos("<w:cols") < pos("<w:docGrid"));
        assert!(pos("<w:docGrid") < pos("<w:sectPrChange"));

        let idx = DocumentIndex::parse(&updated).unwrap();
        let insp = inspect_formatting(&updated, &idx, None).unwrap();
        let pg = insp.page_layout.unwrap();
        assert_eq!(pg.doc_grid_type.as_deref(), Some("linesAndChars"));
        assert_eq!(pg.doc_grid_line_pitch, Some(317));
        assert_eq!(pg.doc_grid_char_space, Some(9807));

        let (reset_doc, _) = format_page(
            &updated,
            &PageLayoutSpec {
                doc_grid: Some(DocGridKind::Default),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(reset_doc.contains(r#"<w:docGrid w:type="default"/>"#));
    }

    #[test]
    fn pagination_controls_respect_ct_ppr_schema_order_and_inspect() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/></w:numPr><w:jc w:val="left"/></w:pPr><w:r><w:t>Section</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (updated, rep) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                keep_next: Some(true),
                keep_lines: Some(true),
                page_break_before: Some(true),
                widow_control: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);

        let ppr_start = updated.find("<w:pPr>").unwrap();
        let ppr_end = updated.find("</w:pPr>").unwrap();
        let ppr = &updated[ppr_start..ppr_end];
        let pos = |tag: &str| ppr.find(tag).unwrap();
        assert!(pos("<w:pStyle") < pos("<w:keepNext"));
        assert!(pos("<w:keepNext") < pos("<w:keepLines"));
        assert!(pos("<w:keepLines") < pos("<w:pageBreakBefore"));
        assert!(pos("<w:pageBreakBefore") < pos("<w:widowControl"));
        assert!(pos("<w:widowControl") < pos("<w:numPr"));
        assert!(pos("<w:numPr") < pos("<w:jc"));
        assert!(ppr.contains(r#"<w:pageBreakBefore w:val="1"/>"#));
        assert!(ppr.contains(r#"<w:widowControl w:val="0"/>"#));

        let idx2 = DocumentIndex::parse(&updated).unwrap();
        let insp = inspect_formatting(&updated, &idx2, None).unwrap();
        assert_eq!(insp.paragraphs[0].keep_next, Some(true));
        assert_eq!(insp.paragraphs[0].page_break_before, Some(true));
        assert_eq!(insp.paragraphs[0].widow_control, Some(false));
    }

    #[test]
    fn multi_column_cols_respects_ct_sectpr_order_and_inspect() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Two column body.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:bottom="1440" w:left="1440" w:right="1440"/><w:pgNumType w:fmt="decimal"/><w:docGrid w:type="lines" w:linePitch="312"/><w:sectPrChange w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let (updated, rep) = format_page(
            doc,
            &PageLayoutSpec {
                columns: Some(2),
                col_space_twips: Some(425),
                col_sep: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);

        let sect_start = updated.find("<w:sectPr>").unwrap();
        let sect_end = updated.find("</w:sectPr>").unwrap();
        let sect = &updated[sect_start..sect_end];
        let pos = |tag: &str| sect.find(tag).unwrap();
        assert!(pos("<w:pgNumType") < pos("<w:cols"));
        assert!(pos("<w:cols") < pos("<w:docGrid"));
        assert!(pos("<w:docGrid") < pos("<w:sectPrChange"));

        let idx = DocumentIndex::parse(&updated).unwrap();
        let insp = inspect_formatting(&updated, &idx, None).unwrap();
        let pg = insp.page_layout.unwrap();
        assert_eq!(pg.columns, Some(2));
        assert_eq!(pg.col_space_twips, Some(425));
        assert_eq!(pg.col_sep, Some(true));

        let (single, _) = format_page(
            &updated,
            &PageLayoutSpec {
                columns: Some(1),
                col_sep: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&single).unwrap();
        let pg2 = inspect_formatting(&single, &idx2, None)
            .unwrap()
            .page_layout
            .unwrap();
        assert_eq!(pg2.columns, Some(1));
        assert_eq!(pg2.col_space_twips, Some(425));
        assert_eq!(pg2.col_sep, None);
    }

    #[test]
    fn suppress_line_numbers_respects_ct_ppr_order_and_inspect() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr><w:pBdr><w:bottom w:val="single" w:sz="4"/></w:pBdr><w:kinsoku w:val="1"/></w:pPr><w:r><w:t>Eq line</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (updated, rep) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                suppress_line_numbers: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);

        let ppr = &updated[updated.find("<w:pPr>").unwrap()..updated.find("</w:pPr>").unwrap()];
        let pos = |tag: &str| ppr.find(tag).unwrap();
        assert!(pos("<w:numPr") < pos("<w:suppressLineNumbers"));
        assert!(pos("<w:suppressLineNumbers") < pos("<w:pBdr"));
        assert!(pos("<w:pBdr") < pos("<w:kinsoku"));
        assert!(ppr.contains(r#"<w:suppressLineNumbers w:val="1"/>"#));

        let idx2 = DocumentIndex::parse(&updated).unwrap();
        let insp = inspect_formatting(&updated, &idx2, None).unwrap();
        assert_eq!(insp.paragraphs[0].suppress_line_numbers, Some(true));

        let (off_doc, _) = format_para(
            &updated,
            &idx2,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                suppress_line_numbers: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(off_doc.contains(r#"<w:suppressLineNumbers w:val="0"/>"#));
    }

    #[test]
    fn audit_font_table_parses_embeds_detects_missing_odttf_and_unembedded_custom_fonts() {
        let font_table_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:font w:name="Times New Roman"/>"#,
            r#"<w:font w:name="CustomSerif"><w:altName w:val="Times New Roman"/><w:charset w:val="00"/><w:family w:val="roman"/><w:pitch w:val="variable"/><w:embedRegular r:id="rId1" w:fontKey="{1111}" w:subsetted="1"/><w:embedBold r:id="rId2" w:fontKey="{2222}"/></w:font>"#,
            r#"</w:fonts>"#,
        );
        let font_rels_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/font1.odttf"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/missing_bold.odttf"/>"#,
            r#"</Relationships>"#,
        );
        let doc_xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="CustomSerif" w:hAnsi="CustomSerif"/></w:rPr><w:t>Body</w:t></w:r><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:t>Std</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let styles_xml = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomHeading"><w:rPr><w:rFonts w:ascii="RareDisplay"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let parts = vec![
            "word/document.xml".to_string(),
            "word/fontTable.xml".to_string(),
            "word/fonts/font1.odttf".to_string(),
        ];

        let rep = audit_font_table(
            Some(font_table_xml),
            Some(font_rels_xml),
            doc_xml,
            Some(styles_xml),
            &parts,
        )
        .unwrap();

        assert!(rep.has_font_table);
        assert_eq!(rep.declared_fonts.len(), 2);
        assert_eq!(rep.declared_fonts[0].name, "Times New Roman");
        assert!(rep.declared_fonts[0].used_in_document);
        let cs = &rep.declared_fonts[1];
        assert_eq!(cs.name, "CustomSerif");
        assert!(cs.is_embedded);
        assert!(cs.used_in_document);
        assert_eq!(cs.embeds.len(), 2);
        assert!(cs.embeds[0].present_in_package);
        assert!(cs.embeds[0].subsetted);
        assert!(!cs.embeds[1].present_in_package);
        assert_eq!(rep.broken_embeds.len(), 1);
        assert_eq!(rep.unembedded_non_standard_fonts, vec!["RareDisplay"]);
    }

    #[test]
    fn outline_lvl_and_caps_set_override_clear_and_schema_order() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:jc w:val="left"/><w:outlineLvl w:val="1"/><w:rPr><w:b/></w:rPr></w:pPr><w:r><w:rPr><w:i/><w:caps/><w:color w:val="111111"/></w:rPr><w:t>Body text with hidden caps.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Plain paragraph.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        // 1. Set outline_lvl=9 and caps=Some(false) (explicit <w:caps w:val="0"/>)
        let (doc1, rep1) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                outline_lvl: Some(Some(9)),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep1.items_updated, 1);
        let ppr = &doc1[doc1.find("<w:pPr>").unwrap()..doc1.find("</w:pPr>").unwrap()];
        assert!(ppr.contains(r#"<w:outlineLvl w:val="9"/>"#));
        assert!(ppr.find("<w:jc").unwrap() < ppr.find("<w:outlineLvl").unwrap());
        assert!(ppr.find("<w:outlineLvl").unwrap() < ppr.find("<w:rPr").unwrap());

        let idx1 = DocumentIndex::parse(&doc1).unwrap();
        let (doc2, rep2) = format_text(
            &doc1,
            &idx1,
            &ParaScope::Range(0, 1),
            &TextFormatSpec {
                caps: Some(Some(false)),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep2.items_updated, 1);
        let rpr = &doc2[doc2.find("<w:rPr><w:i").unwrap()..doc2.find("</w:rPr><w:t>").unwrap()];
        assert!(rpr.contains(r#"<w:caps w:val="0"/>"#));
        assert!(rpr.find("<w:i").unwrap() < rpr.find("<w:caps").unwrap());
        assert!(rpr.find("<w:caps").unwrap() < rpr.find("<w:color").unwrap());

        // 2. Clear outline_lvl and caps completely with Some(None)
        let idx2 = DocumentIndex::parse(&doc2).unwrap();
        let (doc3, _) = format_para(
            &doc2,
            &idx2,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                outline_lvl: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!doc3.contains("w:outlineLvl"));

        let idx3 = DocumentIndex::parse(&doc3).unwrap();
        let (doc4, _) = format_text(
            &doc3,
            &idx3,
            &ParaScope::Range(0, 2),
            &TextFormatSpec {
                caps: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!doc4.contains("w:caps"));
        // Plain paragraph should NOT acquire an empty <w:rPr></w:rPr>.
        assert!(doc4.contains("<w:p><w:r><w:t>Plain paragraph.</w:t></w:r></w:p>"));

        // 3. Re-enable caps with Some(Some(true)) and reject out-of-range outline_lvl > 9
        let idx4 = DocumentIndex::parse(&doc4).unwrap();
        let (doc5, _) = format_text(
            &doc4,
            &idx4,
            &ParaScope::Range(0, 1),
            &TextFormatSpec {
                caps: Some(Some(true)),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(doc5.contains("<w:caps/>"));

        let err = format_para(
            &doc5,
            &idx4,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                outline_lvl: Some(Some(10)),
                ..Default::default()
            },
        );
        assert!(err.is_err());
    }

    #[test]
    fn clean_stray_outline_levels_removes_only_non_heading_strays() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomChap"><w:name w:val="Custom Chapter"/><w:basedOn w:val="Heading1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0: authentic Heading1 with inline outlineLvl -> KEEP
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
            // p1: authentic custom basedOn Heading1 -> KEEP
            r#"<w:p><w:pPr><w:pStyle w:val="CustomChap"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Background Overview</w:t></w:r></w:p>"#,
            // p2: Normal style explicit numbered heading -> KEEP conservatively
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1.1 Study Region</w:t></w:r></w:p>"#,
            // p3: Normal style Chinese chapter heading -> KEEP conservatively
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>第一章 绪论</w:t></w:r></w:p>"#,
            // p4: Normal style long body prose with stray outlineLvl + sibling jc -> CLEAN ONLY outlineLvl
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:jc w:val="both"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>This is a long multi-sentence body paragraph that accidentally inherited an outline level. It must be cleaned while preserving justification.</w:t></w:r></w:p>"#,
            // p5: Figure caption with stray outlineLvl -> CLEAN
            r#"<w:p><w:pPr><w:pStyle w:val="Caption"/><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>Fig. 1 | Spatial distribution of sea surface temperature.</w:t></w:r></w:p>"#,
            // p6: Chinese table caption in Normal style with stray outlineLvl -> CLEAN
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>表1 观测站点经纬度信息</w:t></w:r></w:p>"#,
            // p7: List fragment with stray outlineLvl -> CLEAN
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(1) First data preprocessing step</w:t></w:r></w:p>"#,
            // p8: Bibliography entry starting with "1. " and stray outlineLvl -> CLEAN
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1. Smith, A. et al. Climate variability in CMIP6. Journal of Examples 10, 1–5 (2020).</w:t></w:r></w:p>"#,
            // p9: Table cell paragraph with stray outlineLvl -> CLEAN
            r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1. Baseline cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // p10: Explicit w:val="9" body-text sentinel -> UNTOUCHED
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="9"/></w:pPr><w:r><w:t>Explicit body-text override.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        // Dry run validates and returns transformed preview XML without short-circuiting.
        let (dry_xml, dry_rep) = clean_stray_outline_levels(doc, Some(styles), true).unwrap();
        assert!(wordx_span::verify_well_formed_xml(&dry_xml).is_ok());
        assert!(dry_rep.dry_run);
        assert_eq!(dry_rep.scanned_with_outline_lvl, 10);
        assert_eq!(dry_rep.preserved_heading_count, 4);
        assert_eq!(dry_rep.cleaned_count, 6);
        assert_eq!(dry_rep.para_indices, vec![4, 5, 6, 7, 8, 9]);

        // Live cleanup removes ONLY <w:outlineLvl .../> from p4..=p9
        let (cleaned_xml, rep) = clean_stray_outline_levels(doc, Some(styles), false).unwrap();
        assert_eq!(dry_xml, cleaned_xml);
        assert!(!rep.dry_run);
        assert_eq!(rep.para_indices, vec![4, 5, 6, 7, 8, 9]);
        assert_eq!(rep.cleaned.len(), 6);
        assert!(rep.cleaned[0].preview.contains("long multi-sentence"));
        assert!(rep.cleaned[1].preview.starts_with("Fig. 1"));

        let idx_after = DocumentIndex::parse(&cleaned_xml).unwrap();
        assert_eq!(idx_after.paragraphs.len(), 11);
        // Preserved headings still have outlineLvl
        assert!(
            idx_after.paragraphs[0]
                .span
                .slice(&cleaned_xml)
                .contains(r#"<w:outlineLvl w:val="0"/>"#)
        );
        assert!(
            idx_after.paragraphs[1]
                .span
                .slice(&cleaned_xml)
                .contains(r#"<w:outlineLvl w:val="0"/>"#)
        );
        assert!(
            idx_after.paragraphs[2]
                .span
                .slice(&cleaned_xml)
                .contains(r#"<w:outlineLvl w:val="1"/>"#)
        );
        assert!(
            idx_after.paragraphs[3]
                .span
                .slice(&cleaned_xml)
                .contains(r#"<w:outlineLvl w:val="0"/>"#)
        );
        // Cleaned paragraphs lost outlineLvl while keeping sibling pPr tags
        for i in 4..=9 {
            assert!(
                !idx_after.paragraphs[i]
                    .span
                    .slice(&cleaned_xml)
                    .contains("w:outlineLvl"),
                "p{i} should have lost outlineLvl"
            );
        }
        assert!(
            idx_after.paragraphs[4]
                .span
                .slice(&cleaned_xml)
                .contains(r#"<w:jc w:val="both"/>"#)
        );
        // w:val="9" remains intact
        assert!(
            idx_after.paragraphs[10]
                .span
                .slice(&cleaned_xml)
                .contains(r#"<w:outlineLvl w:val="9"/>"#)
        );

        // Second pass is a clean no-op
        let (noop_xml, noop_rep) =
            clean_stray_outline_levels(&cleaned_xml, Some(styles), false).unwrap();
        assert_eq!(noop_xml, cleaned_xml);
        assert_eq!(noop_rep.cleaned_count, 0);
        assert_eq!(noop_rep.preserved_heading_count, 4);
    }

    #[test]
    fn clear_char_spacing_strips_spacing_and_w_only_when_enabled() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:spacing w:before="120" w:after="120"/></w:pPr>"#,
            r#"<w:r><w:rPr><w:b/><w:spacing w:val="20"/><w:w w:val="120"/><w:sz w:val="24"/></w:rPr><w:t>Expanded</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:spacing w:val="-10"></w:spacing><w:w w:val="90"/></w:rPr><w:t>Condensed</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>Normal</w:t></w:r>"#,
            r#"<w:r><w:t>Plain</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (updated, rep) = format_text(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &TextFormatSpec {
                clear_char_spacing: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(rep.items_updated, 2);
        // Paragraph-level <w:spacing> in <w:pPr> must remain untouched.
        assert!(updated.contains(r#"<w:pPr><w:spacing w:before="120" w:after="120"/></w:pPr>"#));
        // Run-level <w:spacing> and <w:w> are stripped while keeping <w:b/> and <w:sz/>.
        assert!(updated.contains(r#"<w:rPr><w:b/><w:sz w:val="24"/></w:rPr><w:t>Expanded</w:t>"#));
        assert!(updated.contains(r#"<w:rPr></w:rPr><w:t>Condensed</w:t>"#));
        assert!(updated.contains(r#"<w:rPr><w:i/></w:rPr><w:t>Normal</w:t>"#));
        // Plain run without <w:rPr> must not acquire an empty <w:rPr>.
        assert!(updated.contains(r#"<w:r><w:t>Plain</w:t></w:r>"#));
        assert!(!updated.contains(r#"<w:w "#));

        // Second pass is an idempotent no-op.
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        let (noop, rep2) = format_text(
            &updated,
            &idx2,
            &ParaScope::Range(0, 1),
            &TextFormatSpec {
                clear_char_spacing: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep2.items_updated, 0);
        assert_eq!(noop, updated);
    }

    #[test]
    fn hanging_indent_auto_sets_left_when_missing_or_zero_and_honors_explicit_left() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:ind w:firstLine="480"/></w:pPr><w:r><w:t>p0 missing left</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:ind w:left="0" w:leftChars="0"/></w:pPr><w:r><w:t>p1 zero left</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:ind w:left="720"/></w:pPr><w:r><w:t>p2 existing nonzero left</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>p3 chars auto left</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:ind w:left="420"/></w:pPr><w:r><w:t>p4 explicit zero override</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        // p0..p3 with hanging=Twips(420) and left_indent=None
        let (d1, rep1) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 3),
            &ParaFormatSpec {
                hanging: Some(IndentSpec::Twips(420)),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep1.items_updated, 3);
        let idx1 = DocumentIndex::parse(&d1).unwrap();
        let p0 = idx1.paragraphs[0].span.slice(&d1);
        let p1 = idx1.paragraphs[1].span.slice(&d1);
        let p2 = idx1.paragraphs[2].span.slice(&d1);
        assert!(p0.contains(r#"w:hanging="420""#) && p0.contains(r#"w:left="420""#));
        assert!(!p0.contains("w:firstLine"));
        assert!(p1.contains(r#"w:hanging="420""#) && p1.contains(r#"w:left="420""#));
        assert!(!p1.contains("w:leftChars"));
        assert!(p2.contains(r#"w:hanging="420""#) && p2.contains(r#"w:left="720""#));

        // p3 with hanging=Chars(2.0) and left_indent=None
        let (d2, _) = format_para(
            &d1,
            &idx1,
            &ParaScope::Range(3, 4),
            &ParaFormatSpec {
                hanging: Some(IndentSpec::Chars(2.0)),
                ..Default::default()
            },
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&d2).unwrap();
        let p3 = idx2.paragraphs[3].span.slice(&d2);
        assert!(p3.contains(r#"w:hangingChars="200""#));
        assert!(p3.contains(r#"w:hanging="480""#));
        assert!(p3.contains(r#"w:leftChars="200""#));
        assert!(p3.contains(r#"w:left="480""#));

        // p4 with explicit left_indent=Some(Twips(0)) must honor w:left="0"
        let (d3, _) = format_para(
            &d2,
            &idx2,
            &ParaScope::Range(4, 5),
            &ParaFormatSpec {
                hanging: Some(IndentSpec::Twips(420)),
                left_indent: Some(IndentSpec::Twips(0)),
                ..Default::default()
            },
        )
        .unwrap();
        let idx3 = DocumentIndex::parse(&d3).unwrap();
        let p4 = idx3.paragraphs[4].span.slice(&d3);
        assert!(p4.contains(r#"w:hanging="420""#));
        assert!(p4.contains(r#"w:left="0""#));
    }

    #[test]
    fn resolve_scope_list_sorts_deduplicates_and_errors_on_bad_selector() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Alpha</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Beta</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Gamma</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let resolved = resolve_scope(
            &idx,
            &ParaScope::List(vec![
                ParaSelector::Index(2),
                ParaSelector::Index(0),
                ParaSelector::Anchor("Gamma".to_string()),
                ParaSelector::Index(0),
            ]),
        )
        .unwrap();
        assert_eq!(resolved, vec![0, 2]);

        let empty = resolve_scope(&idx, &ParaScope::List(vec![])).unwrap();
        assert!(empty.is_empty());

        let err = resolve_scope(
            &idx,
            &ParaScope::List(vec![
                ParaSelector::Index(0),
                ParaSelector::Anchor("Missing".to_string()),
            ]),
        );
        assert!(err.is_err());
    }

    #[test]
    fn parse_pt_value_accepts_valid_and_rejects_invalid_inputs() {
        assert_eq!(parse_pt_value("0").unwrap(), 0.0);
        assert_eq!(parse_pt_value("6").unwrap(), 6.0);
        assert_eq!(parse_pt_value(" 12.5 ").unwrap(), 12.5);
        assert_eq!(parse_pt_value("0pt").unwrap(), 0.0);
        assert_eq!(parse_pt_value("6PT").unwrap(), 6.0);
        assert_eq!(parse_pt_value("12.5 pt").unwrap(), 12.5);
        assert_eq!(parse_pt_value(" 3.25 Pt ").unwrap(), 3.25);

        for bad in [
            "", "-1", "-0", "-0.5pt", "NaN", "nan", "inf", "-inf", "Infinity", "pt", "12px",
            "12ptpt", "abc", "1e40",
        ] {
            assert!(
                parse_pt_value(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn format_para_rejects_mutually_exclusive_first_line_and_hanging() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:ind w:firstLine="480"/></w:pPr><w:r><w:t>Body paragraph.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let err = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                first_line: Some(IndentSpec::Chars(2.0)),
                hanging: Some(IndentSpec::Twips(420)),
                ..Default::default()
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("--first-line"), "unexpected error: {msg}");
        assert!(msg.contains("--hanging"), "unexpected error: {msg}");
        assert!(
            msg.contains("mutually exclusive"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn replace_font_in_xml_preserves_comments_zotero_and_root_tag() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
            r#"<w:body>"#,
            r#"<!-- <w:rFonts w:eastAsia="瀹嬩綋"/> -->"#,
            r#"<w:p><w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="瀹嬩綋" w:cs="瀹嬩綋" w:hint="eastAsia"/></w:rPr></w:pPr>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="瀹嬩綋" w:eastAsia="瀹嬩綋"/></w:rPr><w:t>测试正文</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"note":"瀹嬩綋"} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );

        let (updated, rep) = replace_font_in_xml(doc, "瀹嬩綋", "宋体").unwrap();
        assert_eq!(rep.replacements, 2);
        assert_eq!(rep.attrs_updated, 4);
        assert_eq!(rep.fonts_removed_duplicate, 0);
        assert_eq!(rep.from, "瀹嬩綋");
        assert_eq!(rep.to, "宋体");
        // Comment and Zotero field instruction must remain intact.
        assert!(updated.contains(r#"<!-- <w:rFonts w:eastAsia="瀹嬩綋"/> -->"#));
        assert!(updated.contains(r#"{"note":"瀹嬩綋"}"#));
        // Unrelated attribute w:hint preserved and font renamed.
        assert!(updated.contains(
            r#"<w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="宋体" w:cs="宋体" w:hint="eastAsia"/>"#
        ));
        assert!(updated.contains(r#"<w:rFonts w:ascii="宋体" w:eastAsia="宋体"/>"#));
        assert!(DocumentIndex::parse(&updated).is_ok());

        // Idempotent second pass makes zero edits.
        let (again, rep2) = replace_font_in_xml(&updated, "瀹嬩綋", "宋体").unwrap();
        assert_eq!(again, updated);
        assert_eq!(rep2.replacements, 0);
        assert_eq!(rep2.attrs_updated, 0);

        // Rejects empty source/target.
        assert!(replace_font_in_xml(doc, "", "宋体").is_err());
        assert!(replace_font_in_xml(doc, "瀹嬩綋", " ").is_err());
    }

    #[test]
    fn replace_font_in_font_table_renames_or_deduplicates_cleanly() {
        // Case 1: Target font absent -> renames w:name in place preserving children.
        let ft_rename = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:font w:name="Times New Roman"><w:charset w:val="00"/></w:font>"#,
            r#"<w:font w:name="瀹嬩綋"><w:charset w:val="86"/><w:family w:val="auto"/></w:font>"#,
            r#"</w:fonts>"#,
        );
        let (renamed, rep1) = replace_font_in_font_table(ft_rename, "瀹嬩綋", "宋体").unwrap();
        assert_eq!(rep1.replacements, 1);
        assert_eq!(rep1.attrs_updated, 1);
        assert_eq!(rep1.fonts_removed_duplicate, 0);
        assert!(renamed.contains(
            r#"<w:font w:name="宋体"><w:charset w:val="86"/><w:family w:val="auto"/></w:font>"#
        ));
        assert!(!renamed.contains("瀹嬩綋"));

        // Case 2: Target font already exists -> deletes redundant garbled <w:font> entry.
        let ft_dedup = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:font w:name="宋体"><w:charset w:val="86"/></w:font>"#,
            r#"<w:font w:name="瀹嬩綋"><w:charset w:val="86"/><w:family w:val="auto"/></w:font>"#,
            r#"<w:font w:name="Times New Roman"/>"#,
            r#"</w:fonts>"#,
        );
        let (deduped, rep2) = replace_font_in_font_table(ft_dedup, "瀹嬩綋", "宋体").unwrap();
        assert_eq!(rep2.replacements, 1);
        assert_eq!(rep2.attrs_updated, 0);
        assert_eq!(rep2.fonts_removed_duplicate, 1);
        assert!(!deduped.contains("瀹嬩綋"));
        assert_eq!(deduped.matches(r#"w:name="宋体""#).count(), 1);
        assert!(deduped.contains(r#"<w:font w:name="Times New Roman"/>"#));

        // Idempotent second pass.
        let (again, rep3) = replace_font_in_font_table(&deduped, "瀹嬩綋", "宋体").unwrap();
        assert_eq!(again, deduped);
        assert_eq!(rep3.replacements, 0);
        assert_eq!(rep3.fonts_removed_duplicate, 0);
    }

    #[test]
    fn clean_unused_fonts_removes_unreferenced_entries_and_orphaned_rels() {
        let ft_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:font w:name="Times New Roman"><w:charset w:val="00"/></w:font>"#,
            r#"<w:font w:name="UsedEmbed"><w:embedRegular r:id="rId1" w:fontKey="{1111}"/></w:font>"#,
            r#"<w:font w:name="UnusedGhost"><w:charset w:val="86"/></w:font>"#,
            r#"<w:font w:name="UnusedEmbed"><w:embedRegular r:id="rId2" w:fontKey="{2222}"/><w:embedBold r:id="rId3"/></w:font>"#,
            r#"<w:font w:name="宋体"/>"#,
            r#"</w:fonts>"#,
        );
        let ft_rels_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/font1.odttf"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/font2.odttf"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/font3.odttf"/>"#,
            r#"</Relationships>"#,
        );
        let doc_xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>Hello 测试</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let styles_xml = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Custom"><w:rPr><w:rFonts w:ascii="UsedEmbed"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );

        let (cleaned_ft, cleaned_rels, rep) =
            clean_unused_fonts_in_font_table(ft_xml, Some(ft_rels_xml), &[doc_xml, styles_xml])
                .unwrap();

        assert_eq!(rep.removed_fonts, vec!["UnusedGhost", "UnusedEmbed"]);
        assert_eq!(rep.kept_fonts, 3);
        assert_eq!(rep.removed_rels, 2);
        assert!(cleaned_ft.contains(r#"w:name="Times New Roman""#));
        assert!(cleaned_ft.contains(r#"w:name="UsedEmbed""#));
        assert!(cleaned_ft.contains(r#"w:name="宋体""#));
        assert!(!cleaned_ft.contains("UnusedGhost"));
        assert!(!cleaned_ft.contains("UnusedEmbed"));

        let rels_out = cleaned_rels.as_deref().unwrap();
        assert!(rels_out.contains(r#"Id="rId1""#));
        assert!(!rels_out.contains(r#"Id="rId2""#));
        assert!(!rels_out.contains(r#"Id="rId3""#));

        // Zero-touch idempotent second pass.
        let (again_ft, again_rels, rep2) = clean_unused_fonts_in_font_table(
            &cleaned_ft,
            cleaned_rels.as_deref(),
            &[doc_xml, styles_xml],
        )
        .unwrap();
        assert_eq!(again_ft, cleaned_ft);
        assert_eq!(again_rels, cleaned_rels);
        assert!(rep2.removed_fonts.is_empty());
        assert_eq!(rep2.kept_fonts, 3);
        assert_eq!(rep2.removed_rels, 0);
    }

    #[test]
    fn line_spacing_twips_and_clear_tabs() {
        assert_eq!(
            LineSpacingSpec::parse("atleast:20pt").unwrap(),
            LineSpacingSpec::AtLeastPt(20.0)
        );
        assert_eq!(
            LineSpacingSpec::parse("at-least:18pt").unwrap(),
            LineSpacingSpec::AtLeastPt(18.0)
        );
        assert_eq!(
            LineSpacingSpec::parse(">=16pt").unwrap(),
            LineSpacingSpec::AtLeastPt(16.0)
        );
        assert_eq!(
            LineSpacingSpec::parse("exact:14pt").unwrap(),
            LineSpacingSpec::ExactPt(14.0)
        );
        assert_eq!(
            LineSpacingSpec::parse("14pt").unwrap(),
            LineSpacingSpec::ExactPt(14.0)
        );
        assert_eq!(
            LineSpacingSpec::parse("1.5").unwrap(),
            LineSpacingSpec::Multiple(1.5)
        );

        for bad in [
            "0",
            "-1.5",
            "NaN",
            "inf",
            "0pt",
            "-5pt",
            "NaNpt",
            "exact:0pt",
            "exact:-2pt",
            "exact:infpt",
            "atleast:0pt",
            "at-least:-3pt",
            ">=NaNpt",
        ] {
            assert!(LineSpacingSpec::parse(bad).is_err(), "should fail: {bad}");
        }

        assert_eq!(parse_length_twips("560tw").unwrap(), 560);
        assert_eq!(parse_length_twips("560twips").unwrap(), 560);
        assert_eq!(parse_length_twips("0").unwrap(), 0);
        assert!(parse_length_twips("-10tw").is_err());
        assert!(parse_length_twips("NaNtw").is_err());
        let err_msg = parse_length_twips("10px").unwrap_err().to_string();
        assert!(err_msg.contains("tw"), "got: {err_msg}");

        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="right" w:pos="8000"/></w:tabs><w:jc w:val="left"/></w:pPr><w:r><w:t>Tab para</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="4000"/></w:tabs></w:pPr><w:r><w:t>Only tabs</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>No pPr</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (cleared, rep) = format_para_with_clear_tabs(
            doc,
            &idx,
            &ParaScope::All {
                include_tables: true,
            },
            &ParaFormatSpec::default(),
            true,
        )
        .unwrap();
        assert_eq!(rep.items_updated, 2);
        assert!(!cleared.contains("<w:tabs"));
        assert!(cleared.contains(r#"<w:jc w:val="left"/>"#));
        // Third paragraph without <w:pPr> must not get an empty <w:pPr></w:pPr>.
        assert!(cleared.contains("<w:p><w:r><w:t>No pPr</w:t></w:r></w:p>"));
    }

    #[test]
    fn format_math_in_scope_limits_patches_and_populates_patched_paras() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/></w:rPr><m:t>-x</m:t></m:r></m:oMath></w:p>"#,
            r#"<w:p><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/></w:rPr><m:t>-y</m:t></m:r></m:oMath></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/></w:rPr><m:t>-z</m:t></m:r></m:oMath></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#,
        );
        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            ..Default::default()
        };

        // Scoped to p1 + table cell p2 (Range(1, 3)): p0 must remain untouched.
        let (scoped, srep) =
            format_math_in_scope(doc, None, Some(&ParaScope::Range(1, 3)), &opts).unwrap();
        assert_eq!(srep.patched_paras, vec![1, 2]);
        assert!(scoped.contains(r#"w:ascii="Arial""#));
        assert!(scoped.contains("<m:t>-x</m:t>"));
        assert!(scoped.contains("<m:t>−y</m:t>"));
        assert!(scoped.contains("<m:t>−z</m:t>"));

        // Whole-doc via format_math populates patched_paras for all 3 paragraphs.
        let (full, frep) = format_math(doc, &opts).unwrap();
        assert_eq!(frep.patched_paras, vec![0, 1, 2]);
        assert!(!full.contains(r#"w:ascii="Arial""#));
        assert!(full.contains("<m:t>−x</m:t>"));
    }

    #[test]
    fn parse_space_pt_accepts_tw_and_applies_to_para() {
        assert!((parse_space_pt("160tw").unwrap() - 8.0).abs() < 1e-6);
        assert!((parse_space_pt("240tw").unwrap() - 12.0).abs() < 1e-6);
        assert!((parse_space_pt("240twips").unwrap() - 12.0).abs() < 1e-6);
        assert!((parse_space_pt("160 TW").unwrap() - 8.0).abs() < 1e-6);
        assert!((parse_space_pt("0tw").unwrap() - 0.0).abs() < 1e-6);
        assert!((parse_space_pt("12pt").unwrap() - 12.0).abs() < 1e-6);
        assert!((parse_space_pt("6").unwrap() - 6.0).abs() < 1e-6);
        assert!((parse_space_pt("0.5in").unwrap() - 36.0).abs() < 1e-6);

        for bad in ["-10tw", "NaNtw", "12px", "-1", ""] {
            assert!(parse_space_pt(bad).is_err(), "expected error for '{bad}'");
        }

        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Target paragraph.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (updated, rep) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                space_before_pt: Some(parse_space_pt("160tw").unwrap()),
                space_after_pt: Some(parse_space_pt("240tw").unwrap()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);
        assert!(updated.contains(r#"w:before="160""#), "{updated}");
        assert!(updated.contains(r#"w:after="240""#), "{updated}");
    }

    #[test]
    fn gutter_and_multi_section_inspect_with_settings() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Front matter</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Main body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="0"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let (updated, rep) = crate::layout::update_section_layout(
            doc,
            Some(1),
            &PageLayoutSpec {
                margin_gutter: Some(567),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);
        assert!(updated.contains(r#"w:gutter="567""#), "{updated}");

        let settings = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:mirrorMargins/><w:evenAndOddHeaders/></w:settings>"#;
        let idx = DocumentIndex::parse(&updated).unwrap();
        let insp = inspect_formatting_with_settings(&updated, Some(settings), &idx, None).unwrap();
        assert_eq!(insp.mirror_margins, Some(true));
        assert_eq!(insp.even_and_odd_headers, Some(true));
        let pg = insp.page_layout.unwrap();
        assert_eq!(pg.margin_gutter_twips, Some(567));
        assert_eq!(insp.sections.len(), 2);
        assert_eq!(insp.sections[0].margins.gutter, Some(284));
        assert_eq!(insp.sections[1].margins.gutter, Some(567));
        assert_eq!(insp.sections[0].mirror_margins, Some(true));
        assert_eq!(insp.sections[1].even_and_odd_headers, Some(true));
    }

    #[test]
    fn format_inspect_reports_east_asia_cs_and_guards_rpr_change_and_fallback() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Mixed 中英文 text</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:jc w:val="left"/><w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:jc w:val="right"/></w:pPr></w:pPrChange></w:pPr>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Georgia" w:cs="Arial"></w:rFonts><w:rPrChange w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:rFonts w:ascii="Comic Sans MS" w:eastAsia="KaiTi"/><w:sz w:val="40"/><w:color w:val="FF0000"/></w:rPr></w:rPrChange><w:sz w:val="24"/><w:color w:val="000000"/></w:rPr><w:t>Live</w:t></w:r>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="wps"/><mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="FallbackFont"/></w:rPr><w:t>Fallback</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
            r#"</w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx0 = DocumentIndex::parse(base_doc).unwrap();
        let (formatted, _) = format_text(
            base_doc,
            &idx0,
            &ParaScope::Single(ParaSelector::Index(0)),
            &TextFormatSpec {
                font: Some("Times New Roman".to_string()),
                east_asia: Some("SimSun".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let idx1 = DocumentIndex::parse(&formatted).unwrap();
        let insp = inspect_formatting(&formatted, &idx1, None).unwrap();

        assert_eq!(
            insp.paragraphs[0].fonts,
            vec!["Times New Roman".to_string(), "SimSun".to_string()]
        );
        assert_eq!(insp.font_counts.get("Times New Roman"), Some(&1));
        assert_eq!(insp.font_counts.get("SimSun"), Some(&1));

        assert_eq!(insp.paragraphs[1].align.as_deref(), Some("left"));
        assert_eq!(
            insp.paragraphs[1].fonts,
            vec!["Georgia".to_string(), "Arial".to_string()]
        );
        assert_eq!(insp.paragraphs[1].sizes_pt, vec![12.0]);
        assert_eq!(insp.paragraphs[1].colors, vec!["000000".to_string()]);
        assert!(!insp.font_counts.contains_key("Comic Sans MS"));
        assert!(!insp.font_counts.contains_key("KaiTi"));
        assert!(!insp.font_counts.contains_key("FallbackFont"));
    }

    #[test]
    fn format_page_inserts_doc_grid_after_all_preceding_sect_pr_elements() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr>"#,
            r#"<w:pgSz w:w="11906" w:h="16838"/>"#,
            r#"<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>"#,
            r#"<w:formProt w:val="0"/>"#,
            r#"<w:vAlign w:val="top"/>"#,
            r#"<w:noEndnote/>"#,
            r#"<w:bidi/>"#,
            r#"<w:rtlGutter/>"#,
            r#"<w:printerSettings r:id="rId9"/>"#,
            r#"<w:customUnknown/>"#,
            r#"</w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let (updated, rep) = format_page(
            doc,
            &PageLayoutSpec {
                doc_grid: Some(DocGridKind::Lines),
                lines_per_page: Some(40),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);

        let pos = |tag: &str| {
            updated
                .find(tag)
                .unwrap_or_else(|| panic!("missing {tag} in {updated}"))
        };
        let doc_grid_pos = pos("<w:docGrid ");
        assert!(pos("<w:formProt ") < doc_grid_pos, "{updated}");
        assert!(pos("<w:vAlign ") < doc_grid_pos, "{updated}");
        assert!(pos("<w:noEndnote/>") < doc_grid_pos, "{updated}");
        assert!(pos("<w:bidi/>") < doc_grid_pos, "{updated}");
        assert!(pos("<w:rtlGutter/>") < doc_grid_pos, "{updated}");
        assert!(doc_grid_pos < pos("<w:printerSettings "), "{updated}");
        assert!(doc_grid_pos < pos("<w:customUnknown/>"), "{updated}");
    }

    #[test]
    fn format_text_isolates_vml_pict_and_drawing_textbox_runs_and_fields() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:v="urn:schemas-microsoft-com:vml" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">"#,
            r#"<w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:pict><v:rect><v:textbox><w:txbxContent><w:p>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>Legacy box</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin">ignored</w:fldChar></w:r>"#,
            r#"</w:p></w:txbxContent></v:textbox></v:rect></w:pict></w:r>"#,
            r#"<w:r><w:t>Outer after VML</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p>"#,
            r#"<w:r><w:drawing><wp:inline><wps:txbx><w:txbxContent><w:p>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>Drawing box</w:t></w:r>"#,
            r#"</w:p></w:txbxContent></wps:txbx></wp:inline></w:drawing></w:r>"#,
            r#"<w:r><w:pict/></w:r><w:r><w:object/></w:r><w:r><w:ruby/></w:r>"#,
            r#"<w:r><w:t>Outer after Drawing</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let spec = TextFormatSpec {
            font: Some("Arial".to_string()),
            ..Default::default()
        };

        let (all_updated, all_rep) = format_text(
            doc,
            &idx,
            &ParaScope::All {
                include_tables: false,
            },
            &spec,
        )
        .unwrap();
        wordx_span::verify_well_formed_part_xml(&all_updated).unwrap();
        assert_eq!(all_rep.items_updated, 4);
        assert!(all_updated.contains("Outer after VML"));
        assert!(all_updated.contains("Outer after Drawing"));

        let (single_updated, single_rep) =
            format_text(doc, &idx, &ParaScope::Single(ParaSelector::Index(0)), &spec).unwrap();
        wordx_span::verify_well_formed_part_xml(&single_updated).unwrap();
        assert_eq!(single_rep.items_updated, 1);
        assert!(
            single_updated.contains(r#"<w:rPr><w:b/></w:rPr>"#),
            "outer paragraph scope must not mutate inner VML textbox run: {single_updated}"
        );
    }

    #[test]
    fn format_para_preserves_preceding_comment_mentioning_ppr() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><!-- <w:pPr> old --><w:pPr><w:jc w:val="left"/></w:pPr><w:r><w:t>First</w:t></w:r></w:p>"#,
            r#"<w:p><!-- <w:pPr/> hint --><w:r><w:t>Second</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let spec = ParaFormatSpec {
            space_after_pt: Some(6.0),
            ..Default::default()
        };
        let (updated, rep) = format_para(
            doc,
            &idx,
            &ParaScope::All {
                include_tables: false,
            },
            &spec,
        )
        .unwrap();
        wordx_span::verify_well_formed_part_xml(&updated).unwrap();
        assert_eq!(rep.items_updated, 2);
        assert!(updated.contains("<!-- <w:pPr> old -->"));
        assert!(updated.contains("<!-- <w:pPr/> hint -->"));
        assert_eq!(updated.matches(r#"w:after="120""#).count(), 2);
    }
}
