use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::settings::{
    parse_even_and_odd_headers, parse_mirror_margins, set_even_and_odd_headers,
};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, escape_xml_attr, escape_xml_text,
    verify_well_formed_xml,
};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::footnotes::NoteKind;
use crate::format::{AlignKind, FormatReport, PageLayoutSpec, format_page, patch_sect_pr_xml};

/// Page margins (in twips) extracted from a `<w:sectPr>` element.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionMargins {
    pub top: Option<u32>,
    pub right: Option<u32>,
    pub bottom: Option<u32>,
    pub left: Option<u32>,
    pub header: Option<u32>,
    pub footer: Option<u32>,
    pub gutter: Option<u32>,
}

/// Metadata describing one document section (`<w:sectPr>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionInfo {
    pub index: usize,
    pub is_body_trailing: bool,
    pub para_idx: Option<usize>,
    pub orientation: String,
    pub width_twips: Option<u32>,
    pub height_twips: Option<u32>,
    pub margins: SectionMargins,
    pub title_pg: bool,
    pub page_num_format: Option<String>,
    pub page_num_start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col_space_twips: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col_sep: Option<bool>,
    /// Document-level `<w:mirrorMargins/>` flag from `word/settings.xml`, when inspected with settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_margins: Option<bool>,
    /// Document-level `<w:evenAndOddHeaders/>` flag from `word/settings.xml`, when inspected with settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub even_and_odd_headers: Option<bool>,
}

/// Supported ECMA-376 `<w:pgNumType w:fmt="..."/>` numbering formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageNumberFormat {
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerLetter,
    UpperLetter,
}

impl PageNumberFormat {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decimal" | "arabic" | "1" => Ok(Self::Decimal),
            "lowerroman" | "lower_roman" | "roman" | "i" => Ok(Self::LowerRoman),
            "upperroman" | "upper_roman" => Ok(Self::UpperRoman),
            "lowerletter" | "lower_letter" | "a" => Ok(Self::LowerLetter),
            "upperletter" | "upper_letter" => Ok(Self::UpperLetter),
            other => Err(ReviewError::Edit(format!(
                "unsupported page number format '{other}' (expected decimal, lowerRoman, upperRoman, lowerLetter, or upperLetter)"
            ))),
        }
    }

    pub fn as_w_fmt(self) -> &'static str {
        match self {
            Self::Decimal => "decimal",
            Self::LowerRoman => "lowerRoman",
            Self::UpperRoman => "upperRoman",
            Self::LowerLetter => "lowerLetter",
            Self::UpperLetter => "upperLetter",
        }
    }
}

#[derive(Debug, Clone)]
struct SectChild {
    name: String,
    attrs: Vec<(String, String)>,
    raw_xml: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SectPrSlot {
    pub(crate) span: ByteSpan,
    pub(crate) is_body_trailing: bool,
    pub(crate) para_idx: Option<usize>,
}

/// ECMA-376 `CT_SectPr` child element ordering rank.
fn sect_child_rank(name: &str) -> u8 {
    match name {
        "w:headerReference" => 1,
        "w:footerReference" => 2,
        "w:footnotePr" => 3,
        "w:endnotePr" => 4,
        "w:type" => 5,
        "w:pgSz" => 6,
        "w:pgMar" => 7,
        "w:paperSrc" => 8,
        "w:pgBorders" => 9,
        "w:lnNumType" => 10,
        "w:pgNumType" => 11,
        "w:cols" => 12,
        "w:formProt" => 13,
        "w:vAlign" => 14,
        "w:noEndnote" => 15,
        "w:titlePg" => 16,
        "w:textDirection" => 17,
        "w:bidi" => 18,
        "w:rtlGutter" => 19,
        "w:docGrid" => 20,
        "w:printerSettings" => 21,
        "w:sectPrChange" => 30,
        _ => 25,
    }
}

fn render_empty_tag(name: &str, attrs: &[(String, String)]) -> String {
    if attrs.is_empty() {
        format!("<{name}/>")
    } else {
        let joined: Vec<String> = attrs
            .iter()
            .map(|(k, v)| format!(r#"{k}="{}""#, escape_xml_attr(v)))
            .collect();
        format!("<{name} {}/>", joined.join(" "))
    }
}

fn upsert_attr(attrs: &mut Vec<(String, String)>, key: &str, val: &str) {
    if let Some((_, existing)) = attrs.iter_mut().find(|(k, _)| k == key) {
        *existing = val.to_string();
    } else {
        attrs.push((key.to_string(), val.to_string()));
    }
}

fn upsert_sect_child(children: &mut Vec<SectChild>, name: &str, attrs: Vec<(String, String)>) {
    let raw_xml = render_empty_tag(name, &attrs);
    if let Some(existing) = children.iter_mut().find(|c| c.name == name) {
        existing.attrs = attrs;
        existing.raw_xml = raw_xml;
    } else {
        let rank = sect_child_rank(name);
        let pos = children
            .iter()
            .position(|c| sect_child_rank(&c.name) > rank)
            .unwrap_or(children.len());
        children.insert(
            pos,
            SectChild {
                name: name.to_string(),
                attrs,
                raw_xml,
            },
        );
    }
}

fn parse_sect_children(sect_xml: &str) -> Result<(String, Vec<SectChild>), ReviewError> {
    let mut reader = Reader::from_str(sect_xml);
    reader.config_mut().trim_text(false);

    let mut open_tag = "<w:sectPr>".to_string();
    let mut children = Vec::new();
    let mut depth = 0usize;
    let mut child_start = 0usize;
    let mut child_name = String::new();
    let mut child_attrs: Vec<(String, String)> = Vec::new();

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
                    open_tag = sect_xml[ev_start..ev_end].to_string();
                } else if depth == 1 {
                    child_start = ev_start;
                    child_name = e.name().as_ref().to_string();
                    child_attrs = e
                        .attributes()
                        .flatten()
                        .filter_map(|a| {
                            let k = a.key.as_ref().to_string();
                            let v = a
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .ok()?
                                .into_owned();
                            Some((k, v))
                        })
                        .collect();
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:sectPr" {
                    open_tag = sect_xml[ev_start..ev_end]
                        .trim_end_matches("/>")
                        .trim_end()
                        .to_string()
                        + ">";
                    break;
                } else if depth == 1 {
                    let name = e.name().as_ref().to_string();
                    let attrs = e
                        .attributes()
                        .flatten()
                        .filter_map(|a| {
                            let k = a.key.as_ref().to_string();
                            let v = a
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .ok()?
                                .into_owned();
                            Some((k, v))
                        })
                        .collect();
                    children.push(SectChild {
                        name,
                        attrs,
                        raw_xml: sect_xml[ev_start..ev_end].to_string(),
                    });
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    children.push(SectChild {
                        name: std::mem::take(&mut child_name),
                        attrs: std::mem::take(&mut child_attrs),
                        raw_xml: sect_xml[child_start..ev_end].to_string(),
                    });
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    Ok((open_tag, children))
}

#[derive(Default)]
pub(crate) struct BodySectionSlotScanner {
    slots: Vec<SectPrSlot>,
    in_body: bool,
    tbl_depth: usize,
    p_depth: usize,
    ppr_depth: usize,
    ppr_change_depth: usize,
    sect_change_depth: usize,
    next_para_idx: usize,
    cur_top_para_idx: Option<usize>,
    sect_depth: usize,
    sect_start: usize,
    sect_is_trailing: bool,
    sect_para_idx: Option<usize>,
    mc_fallback_depth: usize,
}

impl BodySectionSlotScanner {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn on_event(&mut self, ev: &Event<'_>, ev_start: usize, ev_end: usize) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    self.mc_fallback_depth += 1;
                    return;
                }
                if self.mc_fallback_depth > 0 {
                    return;
                }
                match qn.as_ref() {
                    "w:body" => self.in_body = true,
                    "w:tbl" if self.in_body => self.tbl_depth += 1,
                    "w:p" if self.in_body => {
                        if self.p_depth == 0 {
                            self.cur_top_para_idx = Some(self.next_para_idx);
                        }
                        self.next_para_idx += 1;
                        self.p_depth += 1;
                    }
                    "w:pPr" if self.in_body && self.p_depth > 0 && self.ppr_change_depth == 0 => {
                        self.ppr_depth += 1;
                    }
                    "w:pPrChange" => self.ppr_change_depth += 1,
                    "w:sectPrChange" => self.sect_change_depth += 1,
                    "w:sectPr"
                        if self.in_body
                            && self.sect_change_depth == 0
                            && self.ppr_change_depth == 0 =>
                    {
                        if self.sect_depth == 0 {
                            self.sect_start = ev_start;
                            self.sect_is_trailing = self.p_depth == 0 && self.tbl_depth == 0;
                            self.sect_para_idx = if self.ppr_depth > 0 {
                                self.cur_top_para_idx
                            } else {
                                None
                            };
                        }
                        self.sect_depth += 1;
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                if self.mc_fallback_depth > 0 {
                    return;
                }
                match e.name().as_ref() {
                    "w:p" if self.in_body => {
                        self.next_para_idx += 1;
                    }
                    "w:sectPr"
                        if self.in_body
                            && self.sect_change_depth == 0
                            && self.ppr_change_depth == 0
                            && self.sect_depth == 0 =>
                    {
                        self.slots.push(SectPrSlot {
                            span: ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            is_body_trailing: self.p_depth == 0 && self.tbl_depth == 0,
                            para_idx: if self.ppr_depth > 0 {
                                self.cur_top_para_idx
                            } else {
                                None
                            },
                        });
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    self.mc_fallback_depth = self.mc_fallback_depth.saturating_sub(1);
                    return;
                }
                if self.mc_fallback_depth > 0 {
                    return;
                }
                match qn.as_ref() {
                    "w:sectPr"
                        if self.in_body
                            && self.sect_change_depth == 0
                            && self.ppr_change_depth == 0
                            && self.sect_depth > 0 =>
                    {
                        self.sect_depth -= 1;
                        if self.sect_depth == 0 {
                            self.slots.push(SectPrSlot {
                                span: ByteSpan {
                                    start: self.sect_start,
                                    end: ev_end,
                                },
                                is_body_trailing: self.sect_is_trailing,
                                para_idx: self.sect_para_idx,
                            });
                        }
                    }
                    "w:sectPrChange" => {
                        self.sect_change_depth = self.sect_change_depth.saturating_sub(1);
                    }
                    "w:pPrChange" => {
                        self.ppr_change_depth = self.ppr_change_depth.saturating_sub(1);
                    }
                    "w:pPr" if self.in_body && self.ppr_change_depth == 0 => {
                        self.ppr_depth = self.ppr_depth.saturating_sub(1);
                    }
                    "w:p" if self.in_body => {
                        self.p_depth = self.p_depth.saturating_sub(1);
                        if self.p_depth == 0 {
                            self.cur_top_para_idx = None;
                        }
                    }
                    "w:tbl" if self.in_body => self.tbl_depth = self.tbl_depth.saturating_sub(1),
                    "w:body" => self.in_body = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(self) -> Vec<SectPrSlot> {
        self.slots
    }
}

pub(crate) fn find_body_section_slots(doc_xml: &str) -> Result<Vec<SectPrSlot>, ReviewError> {
    crate::lint::record_doc_xml_scan();
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut scanner = BodySectionSlotScanner::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        if matches!(ev, Event::Eof) {
            break;
        }
        scanner.on_event(&ev, ev_start, ev_end);
    }

    Ok(scanner.finish())
}

fn attr_u32(attrs: &[(String, String)], key: &str) -> Option<u32> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.trim().parse::<u32>().ok())
}

fn attr_str<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn parse_section_info(
    index: usize,
    slot: &SectPrSlot,
    sect_xml: &str,
) -> Result<SectionInfo, ReviewError> {
    let (_, children) = parse_sect_children(sect_xml)?;
    let mut width_twips = None;
    let mut height_twips = None;
    let mut orient_attr: Option<String> = None;
    let mut margins = SectionMargins::default();
    let mut title_pg = false;
    let mut page_num_format = None;
    let mut page_num_start = None;
    let mut section_type = None;
    let mut columns = None;
    let mut col_space_twips = None;
    let mut col_sep = None;

    for child in &children {
        match child.name.as_str() {
            "w:type" => {
                section_type = attr_str(&child.attrs, "w:val").map(str::to_string);
            }
            "w:pgSz" => {
                width_twips = attr_u32(&child.attrs, "w:w");
                height_twips = attr_u32(&child.attrs, "w:h");
                orient_attr = attr_str(&child.attrs, "w:orient").map(str::to_string);
            }
            "w:pgMar" => {
                margins.top = attr_u32(&child.attrs, "w:top");
                margins.right = attr_u32(&child.attrs, "w:right");
                margins.bottom = attr_u32(&child.attrs, "w:bottom");
                margins.left = attr_u32(&child.attrs, "w:left");
                margins.header = attr_u32(&child.attrs, "w:header");
                margins.footer = attr_u32(&child.attrs, "w:footer");
                margins.gutter = attr_u32(&child.attrs, "w:gutter");
            }
            "w:titlePg" => {
                title_pg = match attr_str(&child.attrs, "w:val") {
                    Some(v) => !matches!(v.trim(), "0" | "false" | "off"),
                    None => true,
                };
            }
            "w:pgNumType" => {
                page_num_format = attr_str(&child.attrs, "w:fmt").map(str::to_string);
                page_num_start = attr_u32(&child.attrs, "w:start");
            }
            "w:cols" => {
                columns = attr_u32(&child.attrs, "w:num");
                col_space_twips = attr_u32(&child.attrs, "w:space");
                col_sep = attr_str(&child.attrs, "w:sep")
                    .map(|v| !matches!(v.trim(), "0" | "false" | "off"));
            }
            _ => {}
        }
    }

    let is_landscape = orient_attr
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("landscape"))
        || matches!((width_twips, height_twips), (Some(w), Some(h)) if w > h);

    Ok(SectionInfo {
        index,
        is_body_trailing: slot.is_body_trailing,
        para_idx: slot.para_idx,
        orientation: if is_landscape {
            "landscape".to_string()
        } else {
            "portrait".to_string()
        },
        width_twips,
        height_twips,
        margins,
        title_pg,
        page_num_format,
        page_num_start,
        section_type,
        columns,
        col_space_twips,
        col_sep,
        mirror_margins: None,
        even_and_odd_headers: None,
    })
}

/// Lists all body sections (inline `<w:p><w:pPr><w:sectPr>` and trailing `<w:body><w:sectPr>`)
/// in document order with geometry, margins, `titlePg`, and page number metadata.
pub fn list_sections(doc_xml: &str) -> Result<Vec<SectionInfo>, ReviewError> {
    let slots = find_body_section_slots(doc_xml)?;
    let mut out = Vec::with_capacity(slots.len());
    for (idx, slot) in slots.iter().enumerate() {
        out.push(parse_section_info(idx, slot, slot.span.slice(doc_xml))?);
    }
    Ok(out)
}

/// Lists all body sections as [`list_sections`] and populates each section's
/// `mirror_margins` and `even_and_odd_headers` flags from `word/settings.xml`.
pub fn list_sections_with_settings(
    doc_xml: &str,
    settings_xml: Option<&str>,
) -> Result<Vec<SectionInfo>, ReviewError> {
    let mut sections = list_sections(doc_xml)?;
    let mirror_margins = parse_mirror_margins(settings_xml);
    let even_and_odd_headers = parse_even_and_odd_headers(settings_xml);
    for sec in &mut sections {
        sec.mirror_margins = Some(mirror_margins);
        sec.even_and_odd_headers = Some(even_and_odd_headers);
    }
    Ok(sections)
}

pub const DEFAULT_A4_WIDTH_TWIPS: u32 = 11_906;
pub const DEFAULT_MARGIN_TWIPS: u32 = 1_440;
pub const DEFAULT_USABLE_WIDTH_TWIPS: u32 = DEFAULT_A4_WIDTH_TWIPS - 2 * DEFAULT_MARGIN_TWIPS;

/// Computes `(usable_width, page_width, margin_left, margin_right, gutter)` in twips
/// from an optional [`SectionInfo`], falling back to A4 portrait (`11906`) with `1440`
/// twip margins and `0` twip gutter when attributes or `<w:sectPr>` are absent.
pub fn section_content_metrics(sect: Option<&SectionInfo>) -> (u32, u32, u32, u32, u32) {
    let pg_w = sect
        .and_then(|s| s.width_twips)
        .unwrap_or(DEFAULT_A4_WIDTH_TWIPS);
    let left = sect
        .and_then(|s| s.margins.left)
        .unwrap_or(DEFAULT_MARGIN_TWIPS);
    let right = sect
        .and_then(|s| s.margins.right)
        .unwrap_or(DEFAULT_MARGIN_TWIPS);
    let gutter = sect.and_then(|s| s.margins.gutter).unwrap_or(0);
    let total_margins = left.saturating_add(right).saturating_add(gutter);
    let usable = pg_w.saturating_sub(total_margins);
    (usable, pg_w, left, right, gutter)
}

fn resolve_usable_width_from_section(sect: Option<&SectionInfo>) -> u32 {
    let (usable, _, _, _, _) = section_content_metrics(sect);
    if usable == 0 {
        DEFAULT_USABLE_WIDTH_TWIPS
    } else {
        usable
    }
}

/// Computes usable section content width (`page_w - margin_left - margin_right - gutter`)
/// in twips for the section enclosing `target_para_idx` (or the trailing body section when `None`).
pub fn section_usable_width_twips(doc_xml: &str, target_para_idx: Option<usize>) -> u32 {
    let Ok(sections) = list_sections(doc_xml) else {
        return DEFAULT_USABLE_WIDTH_TWIPS;
    };
    let sect = match target_para_idx {
        Some(p_idx) => sections
            .iter()
            .find(|s| s.para_idx.is_none_or(|end_p| p_idx <= end_p))
            .or_else(|| sections.last()),
        None => sections
            .iter()
            .rev()
            .find(|s| s.is_body_trailing)
            .or_else(|| sections.last()),
    };
    resolve_usable_width_from_section(sect)
}

/// Computes usable section content width (`page_w - margin_left - margin_right - gutter`)
/// in twips for the section enclosing `byte_offset` inside `word/document.xml`.
pub fn section_usable_width_twips_at_offset(doc_xml: &str, byte_offset: usize) -> u32 {
    let Ok(slots) = find_body_section_slots(doc_xml) else {
        return DEFAULT_USABLE_WIDTH_TWIPS;
    };
    let chosen = slots
        .iter()
        .enumerate()
        .find(|(_, s)| byte_offset <= s.span.end)
        .or_else(|| {
            slots
                .iter()
                .enumerate()
                .rev()
                .find(|(_, s)| s.is_body_trailing)
        })
        .or_else(|| slots.iter().enumerate().next_back());
    let Some((idx, slot)) = chosen else {
        return DEFAULT_USABLE_WIDTH_TWIPS;
    };
    let Ok(info) = parse_section_info(idx, slot, slot.span.slice(doc_xml)) else {
        return DEFAULT_USABLE_WIDTH_TWIPS;
    };
    resolve_usable_width_from_section(Some(&info))
}

/// Computes usable section content width (`page_w - margin_left - margin_right - gutter`)
/// in twips for the section containing `table_idx`.
pub fn section_usable_width_twips_for_table(doc_xml: &str, table_idx: usize) -> u32 {
    let Ok(index) = DocumentIndex::parse(doc_xml) else {
        return DEFAULT_USABLE_WIDTH_TWIPS;
    };
    let Some(tbl) = index.tables.get(table_idx) else {
        return DEFAULT_USABLE_WIDTH_TWIPS;
    };
    section_usable_width_twips_at_offset(doc_xml, tbl.span.start)
}

/// Break kind supported by `insert_section_break` and `wordx format break`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SectionBreakKind {
    Continuous,
    Column,
    Even,
    Odd,
    Page,
    NextPage,
}

impl SectionBreakKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continuous" | "cont" => Ok(Self::Continuous),
            "column" | "col" => Ok(Self::Column),
            "even" | "evenpage" | "even-page" | "even_page" => Ok(Self::Even),
            "odd" | "oddpage" | "odd-page" | "odd_page" => Ok(Self::Odd),
            "page" => Ok(Self::Page),
            "next-page" | "next_page" | "nextpage" | "next" => Ok(Self::NextPage),
            other => Err(ReviewError::Edit(format!(
                "unknown break kind '{other}' (expected continuous|column|even|odd|page|next-page)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continuous => "continuous",
            Self::Column => "column",
            Self::Even => "even",
            Self::Odd => "odd",
            Self::Page => "page",
            Self::NextPage => "next-page",
        }
    }

    pub fn as_ooxml_sect_type(self) -> Option<&'static str> {
        match self {
            Self::Continuous => Some("continuous"),
            Self::Even => Some("evenPage"),
            Self::Odd => Some("oddPage"),
            Self::NextPage => Some("nextPage"),
            Self::Column | Self::Page => None,
        }
    }
}

/// Updates page layout properties (`<w:pgSz>`, `<w:pgMar>`, `<w:lnNumType>`, `<w:cols>`,
/// `<w:docGrid>`) on either a single section (`Some(section_idx)`) or all body sections (`None`).
pub fn update_section_layout(
    doc_xml: &str,
    section_idx: Option<usize>,
    spec: &PageLayoutSpec,
) -> Result<(String, FormatReport), ReviewError> {
    let Some(idx) = section_idx else {
        return format_page(doc_xml, spec);
    };

    let slots = find_body_section_slots(doc_xml)?;
    let slot = slots.get(idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "section index {idx} out of range (0..{})",
            slots.len()
        ))
    })?;
    let updated_sect = patch_sect_pr_xml(slot.span.slice(doc_xml), spec)?;
    let mut patches = PatchSet::new();
    patches.replace(slot.span, updated_sect);
    let updated = patches.apply(doc_xml)?;
    Ok((
        updated,
        FormatReport {
            action: "format_page".to_string(),
            items_updated: 1,
        },
    ))
}

/// Inserts a standalone page-break paragraph (`<w:p><w:r><w:br w:type="page"/></w:r></w:p>`)
/// immediately after the paragraph selected by `after_para`.
pub fn insert_page_break(doc_xml: &str, after_para: &ParaSelector) -> Result<String, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let para = resolve_paragraph(&index, after_para)?;
    if para.in_textbox {
        return Err(ReviewError::Edit(format!(
            "cannot insert a page break after textbox paragraph p{}",
            para.index
        )));
    }
    let mut patches = PatchSet::new();
    patches.insert_at(
        para.span.end,
        r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
    );
    Ok(patches.apply(doc_xml)?)
}

fn top_level_table_span(index: &DocumentIndex, mut table_idx: usize) -> Option<ByteSpan> {
    let mut visited = 0usize;
    loop {
        let tbl = index.tables.get(table_idx)?;
        match tbl.parent_table_idx {
            Some(parent) if visited < index.tables.len() => {
                table_idx = parent;
                visited += 1;
            }
            _ => return Some(tbl.span),
        }
    }
}

pub(crate) fn build_typed_sect_pr(
    base_sect_xml: &str,
    sect_type: Option<&str>,
) -> Result<String, ReviewError> {
    let (open_tag, mut children) = parse_sect_children(base_sect_xml)?;
    if let Some(ty) = sect_type {
        upsert_sect_child(
            &mut children,
            "w:type",
            vec![("w:val".to_string(), ty.to_string())],
        );
    }
    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    Ok(format!("{open_tag}{inner}</w:sectPr>"))
}

fn build_sect_pr_without_type(base_sect_xml: &str) -> Result<String, ReviewError> {
    let (open_tag, mut children) = parse_sect_children(base_sect_xml)?;
    children.retain(|c| c.name != "w:type");
    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    Ok(format!("{open_tag}{inner}</w:sectPr>"))
}

/// Inserts a page, column, or typed section break (`continuous` | `even` | `odd` | `next-page`)
/// immediately after `after_para`. For section breaks, clones inherited geometry/headers onto
/// the break `<w:p><w:pPr><w:sectPr>...</w:sectPr></w:pPr></w:p>` ending the preceding section
/// and sets `<w:type w:val="..."/>` at strict ECMA-376 `CT_SectPr` rank order on the following
/// section's `<w:sectPr>`.
pub fn insert_section_break(
    doc_xml: &str,
    after_para: &ParaSelector,
    kind: SectionBreakKind,
) -> Result<String, ReviewError> {
    if kind == SectionBreakKind::Page {
        return insert_page_break(doc_xml, after_para);
    }

    let index = DocumentIndex::parse(doc_xml)?;
    let para = resolve_paragraph(&index, after_para)?;
    if para.in_textbox {
        return Err(ReviewError::Edit(format!(
            "cannot insert a {} break after textbox paragraph p{}",
            kind.as_str(),
            para.index
        )));
    }

    if kind == SectionBreakKind::Column {
        let mut patches = PatchSet::new();
        patches.insert_at(
            para.span.end,
            r#"<w:p><w:r><w:br w:type="column"/></w:r></w:p>"#,
        );
        return Ok(patches.apply(doc_xml)?);
    }

    let Some(sect_type_val) = kind.as_ooxml_sect_type() else {
        return Err(ReviewError::Edit(
            "non-page/non-column section break must map to OOXML w:type".into(),
        ));
    };
    let after_offset = if let Some(t_idx) = para.table_idx {
        top_level_table_span(&index, t_idx)
            .map(|s| s.end)
            .unwrap_or(para.span.end)
    } else {
        para.span.end
    };

    let slots = find_body_section_slots(doc_xml)?;
    let enclosing_slot = slots.iter().find(|s| s.span.start >= after_offset).cloned();

    let default_sect = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="851" w:footer="992" w:gutter="0"/></w:sectPr>"#;
    let base_sect_xml = enclosing_slot
        .as_ref()
        .or_else(|| slots.last())
        .map(|s| s.span.slice(doc_xml))
        .unwrap_or(default_sect);

    let prev_sect = if enclosing_slot.is_some() {
        build_typed_sect_pr(base_sect_xml, None)?
    } else {
        build_sect_pr_without_type(base_sect_xml)?
    };
    let next_sect = build_typed_sect_pr(base_sect_xml, Some(sect_type_val))?;
    let break_para = format!("<w:p><w:pPr>{prev_sect}</w:pPr></w:p>");

    let mut patches = PatchSet::new();
    if let Some(slot) = enclosing_slot {
        patches.insert_at(after_offset, break_para);
        patches.replace(slot.span, next_sect);
    } else {
        let (_, body_close_start) = find_body_bounds(doc_xml).ok_or_else(|| {
            ReviewError::Edit("missing <w:body> container in document XML".to_string())
        })?;
        if after_offset == body_close_start {
            patches.insert_at(after_offset, format!("{break_para}{next_sect}"));
        } else {
            patches.insert_at(after_offset, break_para);
            patches.insert_at(body_close_start, next_sect);
        }
    }

    Ok(patches.apply(doc_xml)?)
}

fn build_oriented_sect_pr(base_sect_xml: &str, landscape: bool) -> Result<String, ReviewError> {
    let (open_tag, mut children) = parse_sect_children(base_sect_xml)?;

    // Ensure section break starts on a new page (remove continuous type if present).
    children.retain(|c| c.name != "w:type");

    let mut pg_attrs = children
        .iter()
        .find(|c| c.name == "w:pgSz")
        .map(|c| c.attrs.clone())
        .unwrap_or_default();
    let cur_w = attr_u32(&pg_attrs, "w:w").unwrap_or(11906);
    let cur_h = attr_u32(&pg_attrs, "w:h").unwrap_or(16838);
    let (short_side, long_side) = (cur_w.min(cur_h), cur_w.max(cur_h));

    if landscape {
        upsert_attr(&mut pg_attrs, "w:w", &long_side.to_string());
        upsert_attr(&mut pg_attrs, "w:h", &short_side.to_string());
        upsert_attr(&mut pg_attrs, "w:orient", "landscape");
    } else {
        upsert_attr(&mut pg_attrs, "w:w", &short_side.to_string());
        upsert_attr(&mut pg_attrs, "w:h", &long_side.to_string());
        pg_attrs.retain(|(k, _)| k != "w:orient");
    }
    upsert_sect_child(&mut children, "w:pgSz", pg_attrs);

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    Ok(format!("{open_tag}{inner}</w:sectPr>"))
}

pub(crate) fn find_body_bounds(doc_xml: &str) -> Option<(usize, usize)> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut body_open_end = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) if e.name().as_ref() == "w:body" => {
                body_open_end = Some(reader.buffer_position() as usize);
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == "w:body" => {
                if let Some(open_end) = body_open_end {
                    return Some((open_end, ev_start));
                }
            }
            _ => {}
        }
    }
    None
}

/// Wraps paragraphs `[start_para ..= end_para]` (or their enclosing top-level tables)
/// in an isolated landscape `<w:sectPr>` section while preserving headers, footers,
/// margins, and surrounding portrait geometry.
pub fn wrap_range_as_landscape_section(
    doc_xml: &str,
    start_para: &ParaSelector,
    end_para: &ParaSelector,
) -> Result<String, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let p_start = resolve_paragraph(&index, start_para)?;
    let p_end = resolve_paragraph(&index, end_para)?;

    if p_start.in_textbox || p_end.in_textbox {
        return Err(ReviewError::Edit(
            "cannot wrap textbox paragraphs into a body landscape section".to_string(),
        ));
    }
    if p_start.index > p_end.index {
        return Err(ReviewError::Edit(format!(
            "start paragraph p{} comes after end paragraph p{}",
            p_start.index, p_end.index
        )));
    }

    let start_offset = if let Some(t_idx) = p_start.table_idx {
        top_level_table_span(&index, t_idx)
            .map(|s| s.start)
            .unwrap_or(p_start.span.start)
    } else {
        p_start.span.start
    };
    let end_offset = if let Some(t_idx) = p_end.table_idx {
        top_level_table_span(&index, t_idx)
            .map(|s| s.end)
            .unwrap_or(p_end.span.end)
    } else {
        p_end.span.end
    };

    let slots = find_body_section_slots(doc_xml)?;
    let enclosing_slot = slots
        .iter()
        .find(|s| {
            s.span.start >= end_offset
                || (p_end.table_idx.is_none() && s.para_idx == Some(p_end.index))
        })
        .cloned();

    let default_sect = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="851" w:footer="992" w:gutter="0"/></w:sectPr>"#;
    let base_sect_xml = enclosing_slot
        .as_ref()
        .or_else(|| slots.last())
        .map(|s| s.span.slice(doc_xml))
        .unwrap_or(default_sect);

    let portrait_sect = build_oriented_sect_pr(base_sect_xml, false)?;
    let landscape_sect = build_oriented_sect_pr(base_sect_xml, true)?;

    let (body_open_end, body_close_start) = find_body_bounds(doc_xml).ok_or_else(|| {
        ReviewError::Edit("missing <w:body> container in document XML".to_string())
    })?;

    let prev_section_end = slots
        .iter()
        .rev()
        .find(|s| s.span.end <= start_offset)
        .and_then(|s| s.para_idx)
        .and_then(|pi| index.paragraphs.get(pi))
        .map(|p| p.span.end)
        .unwrap_or(body_open_end);
    let has_content_before = prev_section_end < start_offset
        && !doc_xml[prev_section_end..start_offset].trim().is_empty();
    let after_end_limit = enclosing_slot
        .as_ref()
        .map(|s| s.span.start)
        .unwrap_or(body_close_start);
    let has_content_after =
        end_offset < after_end_limit && !doc_xml[end_offset..after_end_limit].trim().is_empty();

    let mut patches = PatchSet::new();
    if has_content_before {
        patches.insert_at(
            start_offset,
            format!("<w:p><w:pPr>{portrait_sect}</w:pPr></w:p>"),
        );
    }

    if has_content_after {
        patches.insert_at(
            end_offset,
            format!("<w:p><w:pPr>{landscape_sect}</w:pPr></w:p>"),
        );
    } else if let Some(slot) = enclosing_slot {
        patches.replace(slot.span, landscape_sect);
    } else {
        patches.insert_at(end_offset, landscape_sect);
    }

    Ok(patches.apply(doc_xml)?)
}

/// Updates `section_idx`'s `<w:pgNumType w:fmt="..." w:start="..."/>` and/or `<w:titlePg/>`
/// in strict ECMA-376 `CT_SectPr` child order via `PatchSet`.
pub fn set_section_page_numbers(
    doc_xml: &str,
    section_idx: usize,
    format: Option<PageNumberFormat>,
    restart_at: Option<u32>,
    title_pg: Option<bool>,
) -> Result<String, ReviewError> {
    let slots = find_body_section_slots(doc_xml)?;
    let slot = slots.get(section_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "section index {section_idx} out of range (0..{})",
            slots.len()
        ))
    })?;

    let existing_sect = slot.span.slice(doc_xml);
    let (open_tag, mut children) = parse_sect_children(existing_sect)?;

    if let Some(tp) = title_pg {
        if tp {
            upsert_sect_child(&mut children, "w:titlePg", Vec::new());
        } else {
            children.retain(|c| c.name != "w:titlePg");
        }
    }

    if format.is_some() || restart_at.is_some() {
        let mut attrs = children
            .iter()
            .find(|c| c.name == "w:pgNumType")
            .map(|c| c.attrs.clone())
            .unwrap_or_default();
        if let Some(fmt) = format {
            upsert_attr(&mut attrs, "w:fmt", fmt.as_w_fmt());
        }
        if let Some(start) = restart_at {
            upsert_attr(&mut attrs, "w:start", &start.to_string());
        }
        upsert_sect_child(&mut children, "w:pgNumType", attrs);
    }

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    let rebuilt = format!("{open_tag}{inner}</w:sectPr>");

    let mut patches = PatchSet::new();
    patches.replace(slot.span, rebuilt);
    Ok(patches.apply(doc_xml)?)
}

/// Target slot (`header` or `footer`) for section header/footer operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderFooterSlot {
    Header,
    Footer,
}

impl HeaderFooterSlot {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "header" | "hdr" => Ok(Self::Header),
            "footer" | "ftr" => Ok(Self::Footer),
            other => Err(ReviewError::Edit(format!(
                "invalid header/footer slot '{other}' (expected header or footer)"
            ))),
        }
    }

    pub fn ref_tag(self) -> &'static str {
        match self {
            Self::Header => "w:headerReference",
            Self::Footer => "w:footerReference",
        }
    }

    pub fn root_tag(self) -> &'static str {
        match self {
            Self::Header => "w:hdr",
            Self::Footer => "w:ftr",
        }
    }

    pub fn part_prefix(self) -> &'static str {
        match self {
            Self::Header => "header",
            Self::Footer => "footer",
        }
    }

    pub fn rel_type(self) -> &'static str {
        match self {
            Self::Header => {
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header"
            }
            Self::Footer => {
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer"
            }
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Header => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"
            }
            Self::Footer => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"
            }
        }
    }
}

/// Section header/footer variant (`default`, `first`, or `even`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderFooterKind {
    Default,
    First,
    Even,
}

impl HeaderFooterKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "odd" => Ok(Self::Default),
            "first" => Ok(Self::First),
            "even" => Ok(Self::Even),
            other => Err(ReviewError::Edit(format!(
                "invalid header/footer kind '{other}' (expected default, first, or even)"
            ))),
        }
    }

    pub fn as_w_type(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::First => "first",
            Self::Even => "even",
        }
    }
}

/// Metadata for a single `<w:headerReference>` or `<w:footerReference>` in a section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderFooterRefInfo {
    pub slot: HeaderFooterSlot,
    pub kind: HeaderFooterKind,
    pub r_id: String,
    pub target: Option<String>,
    pub part_path: Option<String>,
    pub shared: bool,
    pub shared_sections: Vec<usize>,
    pub text_preview: Option<String>,
}

/// Per-section header/footer summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionHeaderFooterInfo {
    pub section_idx: usize,
    pub is_body_trailing: bool,
    pub title_pg: bool,
    pub headers: Vec<HeaderFooterRefInfo>,
    pub footers: Vec<HeaderFooterRefInfo>,
}

/// Full report returned by `list_headers_footers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderFooterListReport {
    pub even_and_odd_headers: bool,
    pub sections: Vec<SectionHeaderFooterInfo>,
}

/// Content & property specification for `set_header_footer`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetHeaderFooterSpec {
    pub text: Option<String>,
    pub align: Option<AlignKind>,
    pub page_num: bool,
    pub num_pages: bool,
    pub style_ref: Option<String>,
    pub title_pg: Option<bool>,
    /// Optional explicit toggle for `<w:evenAndOddHeaders/>` in `word/settings.xml`.
    /// When `None`, `kind == HeaderFooterKind::Even` still enables `<w:evenAndOddHeaders/>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub even_and_odd: Option<bool>,
}

/// Result returned by `set_header_footer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetHeaderFooterResult {
    pub section_idx: usize,
    pub slot: HeaderFooterSlot,
    pub kind: HeaderFooterKind,
    pub r_id: String,
    pub part_path: String,
    pub created_new_part: bool,
    pub title_pg_enabled: bool,
    pub even_and_odd_enabled: bool,
    pub updated_doc_xml: String,
    pub updated_part_xml: String,
    pub updated_content_types_xml: Option<String>,
    pub updated_rels_xml: Option<String>,
    pub updated_settings_xml: Option<String>,
}

/// Result returned by `unlink_header_footer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkHeaderFooterResult {
    pub section_idx: usize,
    pub slot: HeaderFooterSlot,
    pub kind: HeaderFooterKind,
    pub old_r_id: Option<String>,
    pub old_part_path: Option<String>,
    pub new_r_id: String,
    pub new_part_path: String,
    pub cloned_rels_part: Option<(String, String)>,
    pub updated_doc_xml: String,
    pub new_part_xml: String,
    pub updated_content_types_xml: Option<String>,
    pub updated_rels_xml: Option<String>,
    pub updated_settings_xml: Option<String>,
}

fn parse_doc_rels_map(rels_xml: &str) -> Result<(BTreeMap<String, String>, usize), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut map = BTreeMap::new();
    let mut max_id = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "Relationship" =>
            {
                let mut id = None;
                let mut target = None;
                for attr in e.attributes().flatten() {
                    let val = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|v| v.into_owned())
                        .unwrap_or_default();
                    match attr.key.as_ref() {
                        "Id" => {
                            if let Some(num) = val
                                .strip_prefix("rId")
                                .and_then(|s| s.parse::<usize>().ok())
                            {
                                max_id = max_id.max(num);
                            }
                            id = Some(val);
                        }
                        "Target" => target = Some(val),
                        _ => {}
                    }
                }
                if let (Some(k), Some(v)) = (id, target) {
                    map.insert(k, v);
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok((map, max_id))
}

fn resolve_word_part_path(target: &str) -> String {
    let norm = target.replace('\\', "/");
    if let Some(stripped) = norm.strip_prefix('/') {
        stripped.to_string()
    } else if norm.starts_with("word/") {
        norm
    } else {
        format!("word/{}", norm.trim_start_matches("./"))
    }
}

fn settings_has_even_and_odd(settings_xml: Option<&str>) -> bool {
    parse_even_and_odd_headers(settings_xml)
}

fn extract_hf_text_preview(part_xml: &str) -> Option<String> {
    let idx = DocumentIndex::parse(part_xml).ok()?;
    let joined: Vec<String> = idx
        .paragraphs
        .iter()
        .map(|p| p.final_text.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(" | "))
    }
}

fn upsert_sect_hf_ref(
    children: &mut Vec<SectChild>,
    slot: HeaderFooterSlot,
    kind: HeaderFooterKind,
    r_id: &str,
) {
    let tag_name = slot.ref_tag();
    let kind_str = kind.as_w_type();
    let attrs = vec![
        ("w:type".to_string(), kind_str.to_string()),
        ("r:id".to_string(), r_id.to_string()),
    ];
    let raw_xml = render_empty_tag(tag_name, &attrs);
    if let Some(existing) = children
        .iter_mut()
        .find(|c| c.name == tag_name && attr_str(&c.attrs, "w:type") == Some(kind_str))
    {
        existing.attrs = attrs;
        existing.raw_xml = raw_xml;
    } else {
        let rank = sect_child_rank(tag_name);
        let pos = children
            .iter()
            .position(|c| sect_child_rank(&c.name) > rank)
            .unwrap_or(children.len());
        children.insert(
            pos,
            SectChild {
                name: tag_name.to_string(),
                attrs,
                raw_xml,
            },
        );
    }
}

fn insert_before_closing_or_expand_root(
    xml: &str,
    close_tag: &str,
    open_prefix: &str,
    insert_xml: &str,
    part_name: &str,
) -> Result<String, ReviewError> {
    let mut patches = PatchSet::new();
    if let Some(pos) = xml.rfind(close_tag) {
        patches.insert_at(pos, insert_xml);
    } else if let Some(start) = xml.find(open_prefix) {
        if let Some(rel_end) = xml[start..].find("/>") {
            let end = start + rel_end + 2;
            let prefix = xml[start..start + rel_end].trim_end();
            patches.replace(
                ByteSpan { start, end },
                format!("{prefix}>{insert_xml}{close_tag}"),
            );
        } else {
            return Err(ReviewError::Xml(format!(
                "missing '{close_tag}' in {part_name}"
            )));
        }
    } else {
        return Err(ReviewError::Xml(format!(
            "missing '{open_prefix}' in {part_name}"
        )));
    }
    Ok(patches.apply(xml)?)
}

fn ensure_hf_in_content_types(
    ct_xml: &str,
    part_path: &str,
    content_type: &str,
) -> Result<(String, bool), ReviewError> {
    let target_part = if part_path.starts_with('/') {
        part_path.to_string()
    } else {
        format!("/{part_path}")
    };
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "Override" =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == "PartName" && attr.value.as_ref() == target_part {
                        return Ok((ct_xml.to_string(), false));
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let tag = format!(
        r#"<Override PartName="{}" ContentType="{}"/>"#,
        escape_xml_attr(&target_part),
        escape_xml_attr(content_type)
    );
    let updated = insert_before_closing_or_expand_root(
        ct_xml,
        "</Types>",
        "<Types",
        &tag,
        "[Content_Types].xml",
    )?;
    Ok((updated, true))
}

fn append_hf_relationship(
    rels_xml: &str,
    rel_type: &str,
    target_rel: &str,
) -> Result<(String, String), ReviewError> {
    let (_, max_id) = parse_doc_rels_map(rels_xml)?;
    let new_rid = format!("rId{}", max_id + 1);
    let tag = format!(
        r#"<Relationship Id="{new_rid}" Type="{}" Target="{}"/>"#,
        escape_xml_attr(rel_type),
        escape_xml_attr(target_rel)
    );
    let updated = insert_before_closing_or_expand_root(
        rels_xml,
        "</Relationships>",
        "<Relationships",
        &tag,
        "word/_rels/document.xml.rels",
    )?;
    Ok((updated, new_rid))
}

fn allocate_next_hf_part_name(
    slot: HeaderFooterSlot,
    existing_part_names: &[String],
    rels_map: &BTreeMap<String, String>,
) -> (String, String) {
    let mut used: BTreeSet<String> = existing_part_names
        .iter()
        .map(|s| s.replace('\\', "/").trim_start_matches('/').to_string())
        .collect();
    for target in rels_map.values() {
        used.insert(resolve_word_part_path(target));
    }

    let prefix = slot.part_prefix();
    let mut n = 1usize;
    loop {
        let rel_target = format!("{prefix}{n}.xml");
        let full_path = format!("word/{rel_target}");
        if !used.contains(&full_path) {
            return (rel_target, full_path);
        }
        n += 1;
    }
}

fn build_simple_field_runs(instr: &str, placeholder: &str) -> String {
    format!(
        concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>{}</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        ),
        escape_xml_text(instr),
        escape_xml_text(placeholder),
    )
}

fn compile_hf_inline(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open_idx) = rest.find("{{") {
        let before = &rest[..open_idx];
        if !before.is_empty() {
            out.push_str(&RunBuilder::new(before).build_xml());
        }
        let after_open = &rest[open_idx + 2..];
        if let Some(close_idx) = after_open.find("}}") {
            let token = after_open[..close_idx].trim();
            let upper = token.to_ascii_uppercase();
            if upper == "PAGE" {
                out.push_str(&build_simple_field_runs(" PAGE ", "1"));
            } else if upper == "NUMPAGES" {
                out.push_str(&build_simple_field_runs(" NUMPAGES ", "1"));
            } else if upper == "SECTIONPAGES" {
                out.push_str(&build_simple_field_runs(" SECTIONPAGES ", "1"));
            } else if let Some(style_arg) = token
                .strip_prefix("STYLEREF:")
                .or_else(|| token.strip_prefix("styleref:"))
                .or_else(|| token.strip_prefix("StyleRef:"))
            {
                let clean = style_arg.trim().replace('"', "");
                let instr = format!(r#" STYLEREF "{clean}" "#);
                out.push_str(&build_simple_field_runs(&instr, &clean));
            } else {
                let literal = &rest[open_idx..open_idx + 2 + close_idx + 2];
                out.push_str(&RunBuilder::new(literal).build_xml());
            }
            rest = &after_open[close_idx + 2..];
        } else {
            out.push_str(&RunBuilder::new(rest).build_xml());
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        out.push_str(&RunBuilder::new(rest).build_xml());
    }
    out
}

fn build_header_footer_paragraphs_xml(spec: &SetHeaderFooterSpec) -> String {
    let mut raw_text = spec.text.clone().unwrap_or_default();

    if let Some(ref st) = spec.style_ref {
        if !raw_text.to_ascii_uppercase().contains("{{STYLEREF:") {
            let token = format!("{{{{STYLEREF:{}}}}}", st.trim());
            if raw_text.is_empty() {
                raw_text = token;
            } else {
                raw_text = format!("{token} {raw_text}");
            }
        }
    }

    let has_page_token = raw_text.to_ascii_uppercase().contains("{{PAGE}}");
    let has_numpages_token = raw_text.to_ascii_uppercase().contains("{{NUMPAGES}}");

    if spec.page_num && !has_page_token {
        let suffix = if spec.num_pages && !has_numpages_token {
            "{{PAGE}} / {{NUMPAGES}}".to_string()
        } else {
            "{{PAGE}}".to_string()
        };
        if raw_text.is_empty() {
            raw_text = suffix;
        } else {
            raw_text = format!("{raw_text} | {suffix}");
        }
    } else if spec.num_pages && !has_numpages_token {
        if raw_text.is_empty() {
            raw_text = "{{NUMPAGES}}".to_string();
        } else {
            raw_text = format!("{raw_text} / {{{{NUMPAGES}}}}");
        }
    }

    let ppr_xml = match spec.align {
        Some(al) => {
            let jc = al.as_w_val();
            format!(r#"<w:pPr><w:jc w:val="{jc}"/></w:pPr>"#)
        }
        None => String::new(),
    };

    if raw_text.is_empty() {
        return format!("<w:p>{ppr_xml}</w:p>");
    }

    let mut out = String::new();
    for raw_line in raw_text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        let runs = compile_hf_inline(line);
        out.push_str(&format!("<w:p>{ppr_xml}{runs}</w:p>"));
    }
    out
}

fn wrap_new_header_footer_xml(
    slot: HeaderFooterSlot,
    paras_xml: &str,
) -> Result<String, ReviewError> {
    let root = slot.root_tag();
    let xml = format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<{root} xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
            r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"mc:Ignorable="w14">{paras_xml}</{root}>"#,
        ),
        root = root,
        paras_xml = paras_xml,
    );
    verify_well_formed_xml(&xml)?;
    DocumentIndex::parse(&xml)?;
    Ok(xml)
}

fn replace_header_footer_part_body(
    existing_xml: &str,
    slot: HeaderFooterSlot,
    paras_xml: &str,
) -> Result<String, ReviewError> {
    let root = slot.root_tag();
    let open_prefix = format!("<{root}");
    let close_tag = format!("</{root}>");

    let mut reader = Reader::from_str(existing_xml);
    reader.config_mut().trim_text(false);
    let mut open_end: Option<usize> = None;
    let mut close_start: Option<usize> = None;
    let mut self_closing: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == root && open_end.is_none() => {
                open_end = Some(ev_end);
            }
            Event::Empty(ref e) if e.name().as_ref() == root && open_end.is_none() => {
                self_closing = Some(ByteSpan {
                    start: ev_start,
                    end: ev_end,
                });
                break;
            }
            Event::End(ref e) if e.name().as_ref() == root => {
                close_start = Some(ev_start);
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    if let Some(sp) = self_closing {
        let prefix = sp.slice(existing_xml).trim_end_matches("/>").trim_end();
        patches.replace(sp, format!("{prefix}>{paras_xml}{close_tag}"));
    } else if let (Some(oe), Some(cs)) = (open_end, close_start) {
        patches.replace(ByteSpan { start: oe, end: cs }, paras_xml);
    } else {
        return Err(ReviewError::Xml(format!(
            "missing '{open_prefix}' root element in header/footer XML"
        )));
    }

    Ok(patches.apply(existing_xml)?)
}

/// Lists all sections with their bound `<w:headerReference>` / `<w:footerReference>`
/// parts (`default`, `first`, `even`), sharing status across sections, `titlePg`,
/// and `settings.xml` `evenAndOddHeaders`.
pub fn list_headers_footers(
    doc_xml: &str,
    rels_xml: Option<&str>,
    settings_xml: Option<&str>,
    part_contents: &BTreeMap<String, String>,
) -> Result<HeaderFooterListReport, ReviewError> {
    let slots = find_body_section_slots(doc_xml)?;
    let rels_map = if let Some(rxml) = rels_xml {
        parse_doc_rels_map(rxml)?.0
    } else {
        BTreeMap::new()
    };

    // First pass: collect raw references per section and count sharing by part/rId.
    struct RawRef {
        slot: HeaderFooterSlot,
        kind: HeaderFooterKind,
        r_id: String,
        target: Option<String>,
        part_path: Option<String>,
    }

    let mut per_section_raw: Vec<(bool, bool, Vec<RawRef>)> = Vec::with_capacity(slots.len());
    let mut part_or_rid_sections: BTreeMap<String, Vec<usize>> = BTreeMap::new();

    for (sec_idx, slot) in slots.iter().enumerate() {
        let sect_xml = slot.span.slice(doc_xml);
        let (_, children) = parse_sect_children(sect_xml)?;
        let mut title_pg = false;
        let mut refs = Vec::new();

        for c in &children {
            match c.name.as_str() {
                "w:titlePg" => {
                    title_pg = match attr_str(&c.attrs, "w:val") {
                        Some(v) => !matches!(v.trim(), "0" | "false" | "off"),
                        None => true,
                    };
                }
                "w:headerReference" | "w:footerReference" => {
                    let hf_slot = if c.name == "w:headerReference" {
                        HeaderFooterSlot::Header
                    } else {
                        HeaderFooterSlot::Footer
                    };
                    let kind = attr_str(&c.attrs, "w:type")
                        .and_then(|t| HeaderFooterKind::parse(t).ok())
                        .unwrap_or(HeaderFooterKind::Default);
                    let r_id = attr_str(&c.attrs, "r:id").unwrap_or("").to_string();
                    let target = rels_map.get(&r_id).cloned();
                    let part_path = target.as_deref().map(resolve_word_part_path);
                    let share_key = part_path.clone().unwrap_or_else(|| format!("rid:{r_id}"));
                    part_or_rid_sections
                        .entry(share_key)
                        .or_default()
                        .push(sec_idx);
                    refs.push(RawRef {
                        slot: hf_slot,
                        kind,
                        r_id,
                        target,
                        part_path,
                    });
                }
                _ => {}
            }
        }
        per_section_raw.push((slot.is_body_trailing, title_pg, refs));
    }

    let mut sections = Vec::with_capacity(per_section_raw.len());
    for (sec_idx, (is_body_trailing, title_pg, raw_refs)) in per_section_raw.into_iter().enumerate()
    {
        let mut headers = Vec::new();
        let mut footers = Vec::new();

        for r in raw_refs {
            let share_key = r
                .part_path
                .clone()
                .unwrap_or_else(|| format!("rid:{}", r.r_id));
            let shared_sections: Vec<usize> = part_or_rid_sections
                .get(&share_key)
                .map(|v| {
                    let mut others: Vec<usize> =
                        v.iter().copied().filter(|&i| i != sec_idx).collect();
                    others.sort_unstable();
                    others.dedup();
                    others
                })
                .unwrap_or_default();
            let text_preview = r
                .part_path
                .as_deref()
                .and_then(|pp| part_contents.get(pp))
                .and_then(|xml| extract_hf_text_preview(xml));

            let info = HeaderFooterRefInfo {
                slot: r.slot,
                kind: r.kind,
                r_id: r.r_id,
                target: r.target,
                part_path: r.part_path,
                shared: !shared_sections.is_empty(),
                shared_sections,
                text_preview,
            };
            match r.slot {
                HeaderFooterSlot::Header => headers.push(info),
                HeaderFooterSlot::Footer => footers.push(info),
            }
        }

        sections.push(SectionHeaderFooterInfo {
            section_idx: sec_idx,
            is_body_trailing,
            title_pg,
            headers,
            footers,
        });
    }

    Ok(HeaderFooterListReport {
        even_and_odd_headers: settings_has_even_and_odd(settings_xml),
        sections,
    })
}

/// Creates or updates a section's `header`/`footer` (`default`/`first`/`even`).
/// Creates a new `word/headerN.xml`/`word/footerN.xml` + `[Content_Types].xml`
/// + `word/_rels/document.xml.rels` entries when absent, keeps strict `CT_SectPr`
/// child order, enables `<w:titlePg/>` for `first`, and enables
/// `<w:evenAndOddHeaders/>` in `word/settings.xml` for `even`.
#[allow(clippy::too_many_arguments)]
pub fn set_header_footer(
    doc_xml: &str,
    rels_xml: &str,
    content_types_xml: &str,
    settings_xml: Option<&str>,
    existing_part_names: &[String],
    part_contents: &BTreeMap<String, String>,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind: HeaderFooterKind,
    spec: &SetHeaderFooterSpec,
) -> Result<SetHeaderFooterResult, ReviewError> {
    let slots = find_body_section_slots(doc_xml)?;
    let sect_slot = slots.get(section_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "section index {section_idx} out of range (0..{})",
            slots.len()
        ))
    })?;

    let existing_sect = sect_slot.span.slice(doc_xml);
    let (open_tag, mut children) = parse_sect_children(existing_sect)?;
    let (rels_map, _) = parse_doc_rels_map(rels_xml)?;

    let existing_ref_rid = children
        .iter()
        .find(|c| {
            c.name == slot.ref_tag() && attr_str(&c.attrs, "w:type") == Some(kind.as_w_type())
        })
        .and_then(|c| attr_str(&c.attrs, "r:id").map(str::to_string));

    let paras_xml = build_header_footer_paragraphs_xml(spec);

    let (
        r_id,
        part_path,
        created_new_part,
        updated_part_xml,
        updated_rels_xml,
        updated_content_types_xml,
    ) = if let Some(ref rid) = existing_ref_rid {
        let part_path = rels_map
            .get(rid)
            .map(|t| resolve_word_part_path(t))
            .ok_or_else(|| {
                ReviewError::Edit(format!(
                    "section {section_idx} references missing relationship '{rid}'"
                ))
            })?;
        let updated_part = if let Some(prev_xml) = part_contents.get(&part_path) {
            replace_header_footer_part_body(prev_xml, slot, &paras_xml)?
        } else {
            wrap_new_header_footer_xml(slot, &paras_xml)?
        };
        let (ct_out, ct_changed) =
            ensure_hf_in_content_types(content_types_xml, &part_path, slot.content_type())?;
        (
            rid.clone(),
            part_path,
            false,
            updated_part,
            None,
            if ct_changed { Some(ct_out) } else { None },
        )
    } else {
        let (rel_target, full_path) =
            allocate_next_hf_part_name(slot, existing_part_names, &rels_map);
        let (rels_out, new_rid) = append_hf_relationship(rels_xml, slot.rel_type(), &rel_target)?;
        let (ct_out, ct_changed) =
            ensure_hf_in_content_types(content_types_xml, &full_path, slot.content_type())?;
        let new_part_xml = wrap_new_header_footer_xml(slot, &paras_xml)?;
        upsert_sect_hf_ref(&mut children, slot, kind, &new_rid);
        (
            new_rid,
            full_path,
            true,
            new_part_xml,
            Some(rels_out),
            if ct_changed { Some(ct_out) } else { None },
        )
    };

    let want_title_pg = match spec.title_pg {
        Some(tp) => Some(tp),
        None if kind == HeaderFooterKind::First => Some(true),
        None => None,
    };
    if let Some(tp) = want_title_pg {
        if tp {
            upsert_sect_child(&mut children, "w:titlePg", Vec::new());
        } else {
            children.retain(|c| c.name != "w:titlePg");
        }
    }
    let title_pg_enabled = children.iter().any(|c| c.name == "w:titlePg");

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    let rebuilt_sect = format!("{open_tag}{inner}</w:sectPr>");
    let mut doc_patches = PatchSet::new();
    doc_patches.replace(sect_slot.span, rebuilt_sect);
    let updated_doc_xml = doc_patches.apply(doc_xml)?;

    let want_even_and_odd = match spec.even_and_odd {
        Some(eo) => Some(eo),
        None if kind == HeaderFooterKind::Even => Some(true),
        None => None,
    };
    let updated_settings_xml = match want_even_and_odd {
        Some(eo) => set_even_and_odd_headers(settings_xml, eo)?,
        None => None,
    };
    let even_and_odd_enabled =
        settings_has_even_and_odd(updated_settings_xml.as_deref().or(settings_xml));

    Ok(SetHeaderFooterResult {
        section_idx,
        slot,
        kind,
        r_id,
        part_path,
        created_new_part,
        title_pg_enabled,
        even_and_odd_enabled,
        updated_doc_xml,
        updated_part_xml,
        updated_content_types_xml,
        updated_rels_xml,
        updated_settings_xml,
    })
}

/// Unlinks `section_idx`'s `header`/`footer` (`default`/`first`/`even`) from any
/// shared section part by cloning the XML (and any part-level `.rels`) into a new
/// unique `word/headerM.xml`/`word/footerM.xml` + new `rId`, or creates a fresh
/// empty part when missing. Leaves all other sections untouched.
#[allow(clippy::too_many_arguments)]
pub fn unlink_header_footer(
    doc_xml: &str,
    rels_xml: &str,
    content_types_xml: &str,
    settings_xml: Option<&str>,
    existing_part_names: &[String],
    part_contents: &BTreeMap<String, String>,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind: HeaderFooterKind,
) -> Result<UnlinkHeaderFooterResult, ReviewError> {
    let list_rep = list_headers_footers(doc_xml, Some(rels_xml), settings_xml, part_contents)?;
    let sec_info = list_rep.sections.get(section_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "section index {section_idx} out of range (0..{})",
            list_rep.sections.len()
        ))
    })?;

    let refs = match slot {
        HeaderFooterSlot::Header => &sec_info.headers,
        HeaderFooterSlot::Footer => &sec_info.footers,
    };
    let existing_ref = refs.iter().find(|r| r.kind == kind).cloned();

    // Already unlinked (unique to this section)? Return idempotent no-op.
    if let Some(ref er) = existing_ref {
        if !er.shared {
            if let Some(ref pp) = er.part_path {
                let existing_xml = match part_contents.get(pp) {
                    Some(xml) => xml.clone(),
                    None => wrap_new_header_footer_xml(slot, "<w:p/>")?,
                };
                return Ok(UnlinkHeaderFooterResult {
                    section_idx,
                    slot,
                    kind,
                    old_r_id: Some(er.r_id.clone()),
                    old_part_path: Some(pp.clone()),
                    new_r_id: er.r_id.clone(),
                    new_part_path: pp.clone(),
                    cloned_rels_part: None,
                    updated_doc_xml: doc_xml.to_string(),
                    new_part_xml: existing_xml,
                    updated_content_types_xml: None,
                    updated_rels_xml: None,
                    updated_settings_xml: None,
                });
            }
        }
    }

    let slots = find_body_section_slots(doc_xml)?;
    let sect_slot = &slots[section_idx];
    let existing_sect = sect_slot.span.slice(doc_xml);
    let (open_tag, mut children) = parse_sect_children(existing_sect)?;
    let (rels_map, _) = parse_doc_rels_map(rels_xml)?;

    let (rel_target, new_part_path) =
        allocate_next_hf_part_name(slot, existing_part_names, &rels_map);
    let (rels_out, new_r_id) = append_hf_relationship(rels_xml, slot.rel_type(), &rel_target)?;
    let (ct_out, ct_changed) =
        ensure_hf_in_content_types(content_types_xml, &new_part_path, slot.content_type())?;

    let old_r_id = existing_ref.as_ref().map(|r| r.r_id.clone());
    let old_part_path = existing_ref.as_ref().and_then(|r| r.part_path.clone());

    let new_part_xml = if let Some(ref old_pp) = old_part_path {
        if let Some(src_xml) = part_contents.get(old_pp) {
            verify_well_formed_xml(src_xml)?;
            src_xml.clone()
        } else {
            wrap_new_header_footer_xml(slot, "<w:p/>")?
        }
    } else {
        wrap_new_header_footer_xml(slot, "<w:p/>")?
    };

    let cloned_rels_part = old_part_path.as_deref().and_then(|old_pp| {
        let old_file = old_pp.rsplit('/').next()?;
        let old_rels_path = format!("word/_rels/{old_file}.rels");
        let rels_content = part_contents.get(&old_rels_path)?;
        let new_file = new_part_path.rsplit('/').next()?;
        let new_rels_path = format!("word/_rels/{new_file}.rels");
        Some((new_rels_path, rels_content.clone()))
    });

    upsert_sect_hf_ref(&mut children, slot, kind, &new_r_id);
    if kind == HeaderFooterKind::First {
        upsert_sect_child(&mut children, "w:titlePg", Vec::new());
    }

    let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
    let rebuilt_sect = format!("{open_tag}{inner}</w:sectPr>");
    let mut doc_patches = PatchSet::new();
    doc_patches.replace(sect_slot.span, rebuilt_sect);
    let updated_doc_xml = doc_patches.apply(doc_xml)?;

    let updated_settings_xml = if kind == HeaderFooterKind::Even {
        set_even_and_odd_headers(settings_xml, true)?
    } else {
        None
    };

    Ok(UnlinkHeaderFooterResult {
        section_idx,
        slot,
        kind,
        old_r_id,
        old_part_path,
        new_r_id,
        new_part_path,
        cloned_rels_part,
        updated_doc_xml,
        new_part_xml,
        updated_content_types_xml: if ct_changed { Some(ct_out) } else { None },
        updated_rels_xml: Some(rels_out),
        updated_settings_xml,
    })
}

/// Numbering restart mode for `<w:footnotePr>` / `<w:endnotePr>` (`<w:numRestart w:val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoteRestart {
    Continuous,
    EachSect,
    EachPage,
}

impl NoteRestart {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continuous" => Ok(Self::Continuous),
            "each-sect" | "each_sect" | "eachsect" | "section" => Ok(Self::EachSect),
            "each-page" | "each_page" | "eachpage" | "page" => Ok(Self::EachPage),
            other => Err(ReviewError::Edit(format!(
                "unsupported note restart mode '{other}' (expected each-sect, each-page, or continuous)"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Continuous => "continuous",
            Self::EachSect => "eachSect",
            Self::EachPage => "eachPage",
        }
    }
}

/// Numbering format for `<w:footnotePr>` / `<w:endnotePr>` (`<w:numFmt w:val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoteNumberFormat {
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerLetter,
    UpperLetter,
    Chicago,
}

impl NoteNumberFormat {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decimal" | "arabic" | "1" => Ok(Self::Decimal),
            "lowerroman" | "lower-roman" | "lower_roman" | "i" => Ok(Self::LowerRoman),
            "upperroman" | "upper-roman" | "upper_roman" => Ok(Self::UpperRoman),
            "lowerletter" | "lower-letter" | "lower_letter" | "a" => Ok(Self::LowerLetter),
            "upperletter" | "upper-letter" | "upper_letter" => Ok(Self::UpperLetter),
            "chicago" | "symbol" => Ok(Self::Chicago),
            other => Err(ReviewError::Edit(format!(
                "unsupported note numbering format '{other}' (expected decimal, lowerRoman, upperRoman, lowerLetter, upperLetter, or chicago)"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Decimal => "decimal",
            Self::LowerRoman => "lowerRoman",
            Self::UpperRoman => "upperRoman",
            Self::LowerLetter => "lowerLetter",
            Self::UpperLetter => "upperLetter",
            Self::Chicago => "chicago",
        }
    }
}

/// Properties to configure on `<w:footnotePr>` or `<w:endnotePr>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePropsSpec {
    pub kind: NoteKind,
    pub section_idx: Option<usize>,
    pub restart: Option<NoteRestart>,
    pub num_fmt: Option<NoteNumberFormat>,
    pub num_start: Option<u32>,
}

impl Default for NotePropsSpec {
    fn default() -> Self {
        Self {
            kind: NoteKind::Footnote,
            section_idx: None,
            restart: None,
            num_fmt: None,
            num_start: None,
        }
    }
}

/// Outcome returned by `set_note_props`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetNotePropsResult {
    pub kind: NoteKind,
    pub section_idx: Option<usize>,
    pub target: String,
    pub restart: Option<NoteRestart>,
    pub num_fmt: Option<NoteNumberFormat>,
    pub num_start: Option<u32>,
    pub updated_doc_xml: Option<String>,
    pub updated_settings_xml: Option<String>,
}

fn note_pr_child_rank(name: &str) -> u8 {
    let local = name.rsplit_once(':').map(|(_, l)| l).unwrap_or(name);
    match local {
        "pos" => 1,
        "numFmt" => 2,
        "numStart" => 3,
        "numRestart" => 4,
        "footnote" | "endnote" => 5,
        _ => 10,
    }
}

fn parse_direct_xml_children(container_xml: &str) -> Result<Vec<(String, String)>, ReviewError> {
    let mut reader = Reader::from_str(container_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut child_start = 0usize;
    let mut child_name = String::new();
    let mut children = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 1 {
                    child_start = ev_start;
                    child_name = e.name().as_ref().to_string();
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1 {
                    let name = e.name().as_ref().to_string();
                    children.push((name, container_xml[ev_start..ev_end].to_string()));
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    children.push((
                        std::mem::take(&mut child_name),
                        container_xml[child_start..ev_end].to_string(),
                    ));
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(children)
}

fn build_note_pr_xml(
    existing_pr_xml: Option<&str>,
    tag_name: &str,
    elem_prefix: &str,
    attr_prefix: &str,
    spec: &NotePropsSpec,
) -> Result<String, ReviewError> {
    let mut children: Vec<(String, String)> = match existing_pr_xml {
        Some(raw) => parse_direct_xml_children(raw)?,
        None => Vec::new(),
    };

    let mut upsert = |local: &str, raw_xml: String| {
        let full_name = format!("{elem_prefix}{local}");
        if let Some((_, existing)) = children
            .iter_mut()
            .find(|(n, _)| n.rsplit_once(':').map(|(_, l)| l).unwrap_or(n) == local)
        {
            *existing = raw_xml;
        } else {
            let rank = note_pr_child_rank(local);
            let pos = children
                .iter()
                .position(|(n, _)| note_pr_child_rank(n) > rank)
                .unwrap_or(children.len());
            children.insert(pos, (full_name, raw_xml));
        }
    };

    if let Some(fmt) = spec.num_fmt {
        upsert(
            "numFmt",
            format!(
                r#"<{elem_prefix}numFmt {attr_prefix}val="{}"/>"#,
                fmt.as_w_val()
            ),
        );
    }
    if let Some(start) = spec.num_start {
        upsert(
            "numStart",
            format!(r#"<{elem_prefix}numStart {attr_prefix}val="{start}"/>"#),
        );
    }
    if let Some(restart) = spec.restart {
        upsert(
            "numRestart",
            format!(
                r#"<{elem_prefix}numRestart {attr_prefix}val="{}"/>"#,
                restart.as_w_val()
            ),
        );
    }

    let inner: String = children.into_iter().map(|(_, raw)| raw).collect();
    Ok(format!("<{tag_name}>{inner}</{tag_name}>"))
}

fn upsert_sect_raw_child(children: &mut Vec<SectChild>, name: &str, raw_xml: String) {
    if let Some(existing) = children.iter_mut().find(|c| c.name == name) {
        existing.attrs.clear();
        existing.raw_xml = raw_xml;
    } else {
        let rank = sect_child_rank(name);
        let pos = children
            .iter()
            .position(|c| sect_child_rank(&c.name) > rank)
            .unwrap_or(children.len());
        children.insert(
            pos,
            SectChild {
                name: name.to_string(),
                attrs: Vec::new(),
                raw_xml,
            },
        );
    }
}

const POST_FOOTNOTE_PR_SETTINGS: &[&str] = &[
    "endnotePr",
    "compat",
    "docVars",
    "rsids",
    "mathPr",
    "uiCompat97To2003",
    "attachedSchema",
    "themeFontLang",
    "clrSchemeMapping",
    "doNotIncludeSubdocsInStats",
    "doNotAutoCompressPictures",
    "forceUpgrade",
    "captions",
    "readModeInkLockDown",
    "smartTagType",
    "schemaLibrary",
    "shapeDefaults",
    "doNotEmbedSmartTags",
    "compatSetting",
    "decimalSymbol",
    "listSeparator",
    "docId",
    "chartTrackingRefBased",
];

const POST_ENDNOTE_PR_SETTINGS: &[&str] = POST_FOOTNOTE_PR_SETTINGS.split_at(1).1;

const WML_NS_URI: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

struct SettingsRootNs {
    root_qname: String,
    elem_prefix: String,
    attr_prefix: String,
}

fn detect_settings_root_ns(e: &quick_xml::events::BytesStart<'_>) -> SettingsRootNs {
    let root_qname = e.name().as_ref().to_string();
    let elem_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let attr_prefix = if !elem_prefix.is_empty() {
        elem_prefix.clone()
    } else {
        let mut bound_wml = None;
        for attr in e.attributes().flatten() {
            if let Some(p) = attr.key.as_ref().strip_prefix("xmlns:")
                && let Ok(v) = wordx_span::decode_attr_value(&attr)
                && v.trim() == WML_NS_URI
            {
                bound_wml = Some(format!("{p}:"));
                break;
            }
        }
        bound_wml.unwrap_or_default()
    };
    SettingsRootNs {
        root_qname,
        elem_prefix,
        attr_prefix,
    }
}

fn patch_settings_note_pr(
    settings_xml: Option<&str>,
    kind: NoteKind,
    spec: &NotePropsSpec,
) -> Result<String, ReviewError> {
    let target_local = match kind {
        NoteKind::Footnote => "footnotePr",
        NoteKind::Endnote => "endnotePr",
    };

    let Some(xml) = settings_xml else {
        let tag_name = format!("w:{target_local}");
        let pr_xml = build_note_pr_xml(None, &tag_name, "w:", "w:", spec)?;
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="{WML_NS_URI}">{pr_xml}</w:settings>"#
        );
        verify_well_formed_xml(&created)?;
        return Ok(created);
    };

    let post_elements = match kind {
        NoteKind::Footnote => POST_FOOTNOTE_PR_SETTINGS,
        NoteKind::Endnote => POST_ENDNOTE_PR_SETTINGS,
    };

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut in_settings = false;
    let mut settings_ns: Option<SettingsRootNs> = None;
    let mut fallback_depth = 0usize;
    let mut mc_depth = 0usize;
    let mut outer_ac_start: Option<usize> = None;
    let mut existing_start: Option<(usize, usize)> = None;
    let mut existing_span: Option<ByteSpan> = None;
    let mut insert_at: Option<usize> = None;
    let mut empty_settings_span: Option<ByteSpan> = None;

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
                if !in_settings && e.local_name().as_ref() == "settings" {
                    in_settings = true;
                    settings_ns = Some(detect_settings_root_ns(e));
                    depth = 0;
                    continue;
                }
                if !in_settings {
                    continue;
                }
                if matches!(qname, "mc:AlternateContent" | "mc:Choice") {
                    if depth == 0 && mc_depth == 0 && qname == "mc:AlternateContent" {
                        outer_ac_start = Some(ev_start);
                    }
                    mc_depth += 1;
                    continue;
                }
                if depth == 0 {
                    let lname = e.local_name();
                    if lname.as_ref() == target_local && existing_start.is_none() {
                        existing_start = Some((ev_start, depth));
                    } else if insert_at.is_none()
                        && post_elements.iter().any(|p| *p == lname.as_ref())
                    {
                        insert_at = Some(outer_ac_start.unwrap_or(ev_start));
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if fallback_depth > 0 {
                    continue;
                }
                if !in_settings && e.local_name().as_ref() == "settings" {
                    settings_ns = Some(detect_settings_root_ns(e));
                    empty_settings_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    break;
                }
                if !in_settings || matches!(qname, "mc:AlternateContent" | "mc:Choice") {
                    continue;
                }
                if depth == 0 {
                    let lname = e.local_name();
                    if lname.as_ref() == target_local && existing_span.is_none() {
                        existing_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        break;
                    } else if insert_at.is_none()
                        && post_elements.iter().any(|p| *p == lname.as_ref())
                    {
                        insert_at = Some(outer_ac_start.unwrap_or(ev_start));
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 || !in_settings {
                    continue;
                }
                if matches!(qname, "mc:AlternateContent" | "mc:Choice") {
                    mc_depth = mc_depth.saturating_sub(1);
                    if mc_depth == 0 {
                        outer_ac_start = None;
                    }
                    continue;
                }
                if depth == 0 && e.local_name().as_ref() == "settings" {
                    if insert_at.is_none() {
                        insert_at = Some(ev_start);
                    }
                    break;
                }
                depth = depth.saturating_sub(1);
                if let Some((es, ed)) = existing_start
                    && depth == ed
                    && e.local_name().as_ref() == target_local
                {
                    existing_span = Some(ByteSpan {
                        start: es,
                        end: ev_end,
                    });
                    break;
                }
            }
            _ => {}
        }
    }

    let Some(ns) = settings_ns else {
        return Err(ReviewError::Xml(
            "missing <w:settings> root element in word/settings.xml".to_string(),
        ));
    };
    let tag_name = format!("{}{target_local}", ns.elem_prefix);

    let mut patches = PatchSet::new();
    if let Some(sp) = existing_span {
        let rebuilt = build_note_pr_xml(
            Some(sp.slice(xml)),
            &tag_name,
            &ns.elem_prefix,
            &ns.attr_prefix,
            spec,
        )?;
        patches.replace(sp, rebuilt);
    } else if let Some(sp) = empty_settings_span {
        let prefix = sp
            .slice(xml)
            .strip_suffix("/>")
            .map(str::trim_end)
            .ok_or_else(|| {
                ReviewError::Xml("malformed self-closing <settings/> root element".to_string())
            })?;
        let rebuilt = build_note_pr_xml(None, &tag_name, &ns.elem_prefix, &ns.attr_prefix, spec)?;
        patches.replace(sp, format!("{prefix}>{rebuilt}</{}>", ns.root_qname));
    } else if let Some(offset) = insert_at {
        let rebuilt = build_note_pr_xml(None, &tag_name, &ns.elem_prefix, &ns.attr_prefix, spec)?;
        patches.insert_at(offset, rebuilt);
    } else {
        return Err(ReviewError::Xml(
            "missing <w:settings> root element in word/settings.xml".to_string(),
        ));
    }

    let out = patches.apply(xml)?;
    verify_well_formed_xml(&out)?;
    Ok(out)
}

/// Configures `<w:footnotePr>` or `<w:endnotePr>` (`numRestart`, `numFmt`, `numStart`)
/// either on a specific section's `<w:sectPr>` (when `spec.section_idx` is `Some(idx)`,
/// preserving strict ECMA-376 `CT_SectPr` child order) or on `word/settings.xml` (when
/// `spec.section_idx` is `None`, preserving strict `CT_Settings` order and creating
/// `word/settings.xml` cleanly if `settings_xml` is `None`).
pub fn set_note_props(
    doc_xml: &str,
    settings_xml: Option<&str>,
    spec: &NotePropsSpec,
) -> Result<SetNotePropsResult, ReviewError> {
    if spec.restart.is_none() && spec.num_fmt.is_none() && spec.num_start.is_none() {
        return Err(ReviewError::Edit(
            "specify at least one note property (restart, num_fmt, or num_start)".to_string(),
        ));
    }
    if spec.num_start == Some(0) {
        return Err(ReviewError::Edit(
            "num_start must be a positive integer (>= 1)".to_string(),
        ));
    }

    if let Some(sec_idx) = spec.section_idx {
        let slots = find_body_section_slots(doc_xml)?;
        let sect_slot = slots.get(sec_idx).ok_or_else(|| {
            ReviewError::Edit(format!(
                "section index {sec_idx} out of range (0..{})",
                slots.len()
            ))
        })?;
        let tag_name = match spec.kind {
            NoteKind::Footnote => "w:footnotePr",
            NoteKind::Endnote => "w:endnotePr",
        };
        let (open_tag, mut children) = parse_sect_children(sect_slot.span.slice(doc_xml))?;
        let existing_raw = children
            .iter()
            .find(|c| c.name == tag_name)
            .map(|c| c.raw_xml.as_str());
        let rebuilt_pr = build_note_pr_xml(existing_raw, tag_name, "w:", "w:", spec)?;
        upsert_sect_raw_child(&mut children, tag_name, rebuilt_pr);
        let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
        let rebuilt_sect = format!("{open_tag}{inner}</w:sectPr>");

        let mut doc_patches = PatchSet::new();
        doc_patches.replace(sect_slot.span, rebuilt_sect);
        let updated_doc = doc_patches.apply(doc_xml)?;
        verify_well_formed_xml(&updated_doc)?;

        Ok(SetNotePropsResult {
            kind: spec.kind,
            section_idx: Some(sec_idx),
            target: format!("section:{sec_idx}"),
            restart: spec.restart,
            num_fmt: spec.num_fmt,
            num_start: spec.num_start,
            updated_doc_xml: Some(updated_doc),
            updated_settings_xml: None,
        })
    } else {
        let updated_settings = patch_settings_note_pr(settings_xml, spec.kind, spec)?;
        Ok(SetNotePropsResult {
            kind: spec.kind,
            section_idx: None,
            target: "word/settings.xml".to_string(),
            restart: spec.restart,
            num_fmt: spec.num_fmt,
            num_start: spec.num_start,
            updated_doc_xml: None,
            updated_settings_xml: Some(updated_settings),
        })
    }
}

// ---------------------------------------------------------------------------
// VML Header Watermarks & Page Borders (<w:pgBorders>)
// ---------------------------------------------------------------------------

/// Specification for setting or clearing a VML header watermark across sections.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatermarkSpec {
    pub text: String,
    pub color: String,
    pub angle: i32,
    pub font: String,
    pub size_pt: u16,
    pub clear: bool,
    pub section: Option<usize>,
}

/// Result returned by `apply_watermark`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatermarkResult {
    pub cleared: bool,
    pub sections_updated: Vec<usize>,
    pub updated_header_parts: Vec<String>,
    pub created_header_parts: Vec<String>,
    #[serde(skip)]
    pub updated_doc_xml: Option<String>,
    #[serde(skip)]
    pub updated_parts: BTreeMap<String, String>,
    #[serde(skip)]
    pub updated_content_types_xml: Option<String>,
    #[serde(skip)]
    pub updated_rels_xml: Option<String>,
}

/// Supported OOXML `<w:pgBorders>` line styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageBorderStyle {
    Single,
    Double,
    Thick,
    Dotted,
    Dashed,
    Triple,
}

impl PageBorderStyle {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "single" => Ok(Self::Single),
            "double" => Ok(Self::Double),
            "thick" => Ok(Self::Thick),
            "dotted" => Ok(Self::Dotted),
            "dashed" => Ok(Self::Dashed),
            "triple" => Ok(Self::Triple),
            other => Err(ReviewError::Edit(format!(
                "unsupported page border style '{other}' (expected single|double|thick|dotted|dashed|triple)"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Double => "double",
            Self::Thick => "thick",
            Self::Dotted => "dotted",
            Self::Dashed => "dashed",
            Self::Triple => "triple",
        }
    }
}

/// Specification for setting or clearing `<w:pgBorders>` on document sections.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageBorderSpec {
    pub style: PageBorderStyle,
    pub color: String,
    pub sz: u32,
    pub space: u32,
    pub offset_from: Option<String>,
    pub clear: bool,
    pub section: Option<usize>,
}

/// Result returned by `set_page_border`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageBorderResult {
    pub cleared: bool,
    pub sections_updated: Vec<usize>,
    #[serde(skip)]
    pub updated_doc_xml: String,
}

fn build_watermark_paragraph_xml(spec: &WatermarkSpec, norm_color: &str) -> String {
    let font = if spec.font.trim().is_empty() {
        "Times New Roman"
    } else {
        spec.font.trim()
    };
    let font_size_css = if spec.size_pt == 0 {
        "1pt".to_string()
    } else {
        format!("{}pt", spec.size_pt)
    };
    let esc_font = escape_xml_attr(font);
    let esc_text = escape_xml_attr(&spec.text);
    let angle = spec.angle;

    format!(
        concat!(
            r##"<w:p><w:pPr><w:pStyle w:val="Header"/></w:pPr><w:r><w:rPr><w:noProof/></w:rPr><w:pict>"##,
            r##"<v:shapetype id="_x0000_t136" coordsize="21600,21600" o:spt="136" adj="10800" path="m@7,l@8,m@5,21600l@6,21600e">"##,
            r##"<v:formulas>"##,
            r##"<v:f eqn="sum #0 0 10800"/><v:f eqn="prod #0 2 1"/><v:f eqn="sum 21600 0 @1"/>"##,
            r##"<v:f eqn="sum 0 0 @2"/><v:f eqn="sum 21600 0 @3"/><v:f eqn="if @0 @3 0"/>"##,
            r##"<v:f eqn="if @0 21600 @1"/><v:f eqn="if @0 0 @2"/><v:f eqn="if @0 @4 21600"/>"##,
            r##"<v:f eqn="mid @5 @6"/><v:f eqn="mid @8 @5"/><v:f eqn="mid @7 @8"/>"##,
            r##"<v:f eqn="mid @6 @7"/><v:f eqn="sum @6 0 @5"/>"##,
            r##"</v:formulas>"##,
            r##"<v:path textpathok="t" o:connecttype="custom" o:connectlocs="@9,0;@10,10800;@11,21600;@12,10800" o:connectangles="270,180,90,0"/>"##,
            r##"<v:textpath on="t" fitshape="t"/>"##,
            r##"<v:handles><v:h position="#0,bottomRight" xrange="6629,14971"/></v:handles>"##,
            r##"<o:lock v:ext="edit" text="t" shapetype="t"/>"##,
            r##"</v:shapetype>"##,
            r##"<v:shape id="PowerPlusWaterMarkObject1" o:spid="_x0000_s2049" type="#_x0000_t136" "##,
            r##"style="position:absolute;margin-left:0;margin-top:0;width:468pt;height:117pt;rotation:{angle};z-index:-251657216;"##,
            r##"mso-position-horizontal:center;mso-position-horizontal-relative:margin;mso-position-vertical:center;mso-position-vertical-relative:margin" "##,
            r##"o:allowincell="f" fillcolor="#{color}" stroked="f">"##,
            r##"<v:fill opacity=".5"/>"##,
            r##"<v:textpath style="font-family:&quot;{font}&quot;;font-size:{font_size}" string="{text}"/>"##,
            r##"</v:shape></w:pict></w:r></w:p>"##,
        ),
        angle = angle,
        color = norm_color,
        font = esc_font,
        font_size = font_size_css,
        text = esc_text,
    )
}

fn wrap_new_watermark_header_xml(watermark_para_xml: &str) -> Result<String, ReviewError> {
    let xml = format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" "#,
            r#"xmlns:v="urn:schemas-microsoft-com:vml" "#,
            r#"xmlns:o="urn:schemas-microsoft-com:office:office" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
            r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"mc:Ignorable="w14">{watermark_para_xml}</w:hdr>"#,
        ),
        watermark_para_xml = watermark_para_xml,
    );
    verify_well_formed_xml(&xml)?;
    Ok(xml)
}

fn find_watermark_para_spans(
    hdr_xml: &str,
) -> Result<(Option<ByteSpan>, Option<ByteSpan>, Vec<ByteSpan>, bool), ReviewError> {
    let mut reader = Reader::from_str(hdr_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut root_open: Option<ByteSpan> = None;
    let mut root_empty: Option<ByteSpan> = None;
    let mut cur_p_start: Option<usize> = None;
    let mut wm_spans: Vec<ByteSpan> = Vec::new();
    let mut total_blocks = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:hdr" {
                    root_open = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if depth == 1 {
                    let nb = e.name();
                    if nb.as_ref() == "w:p" {
                        cur_p_start = Some(ev_start);
                        total_blocks += 1;
                    } else if nb.as_ref() == "w:tbl" {
                        total_blocks += 1;
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:hdr" {
                    root_empty = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    break;
                } else if depth == 1 && (e.name().as_ref() == "w:p" || e.name().as_ref() == "w:tbl")
                {
                    total_blocks += 1;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 1 && e.name().as_ref() == "w:p" {
                    if let Some(ps) = cur_p_start.take() {
                        let slice = &hdr_xml[ps..ev_end];
                        if slice.contains("PowerPlusWaterMarkObject")
                            || slice.contains("WaterMarkObject")
                        {
                            wm_spans.push(ByteSpan {
                                start: ps,
                                end: ev_end,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let has_other_blocks = total_blocks > wm_spans.len();
    Ok((root_open, root_empty, wm_spans, has_other_blocks))
}

fn upsert_watermark_in_header_xml(
    hdr_xml: &str,
    watermark_para_xml: Option<&str>,
) -> Result<Option<String>, ReviewError> {
    let (root_open, root_empty, wm_spans, has_other_blocks) = find_watermark_para_spans(hdr_xml)?;

    if watermark_para_xml.is_none() && wm_spans.is_empty() {
        return Ok(None);
    }

    if let Some(sp) = root_empty {
        let Some(wm) = watermark_para_xml else {
            return Ok(None);
        };
        let mut open = sp
            .slice(hdr_xml)
            .trim_end_matches("/>")
            .trim_end()
            .to_string();
        if !open.contains("xmlns:v=") {
            open.push_str(r#" xmlns:v="urn:schemas-microsoft-com:vml""#);
        }
        if !open.contains("xmlns:o=") {
            open.push_str(r#" xmlns:o="urn:schemas-microsoft-com:office:office""#);
        }
        let out = format!(
            "{}{open}>{wm}</w:hdr>{}",
            &hdr_xml[..sp.start],
            &hdr_xml[sp.end..]
        );
        verify_well_formed_xml(&out)?;
        return Ok(Some(out));
    }

    let Some(open_sp) = root_open else {
        return Err(ReviewError::Xml("missing <w:hdr> root element".to_string()));
    };

    let mut patches = PatchSet::new();
    for sp in &wm_spans {
        patches.delete(*sp);
    }

    if let Some(wm) = watermark_para_xml {
        patches.insert_at(open_sp.end, wm);
    } else if !has_other_blocks {
        patches.insert_at(open_sp.end, "<w:p/>");
    }

    let mut out = if patches.is_empty() {
        hdr_xml.to_string()
    } else {
        patches.apply(hdr_xml)?
    };

    if watermark_para_xml.is_some() {
        let open_raw = &out[open_sp.start..open_sp.end];
        let mut ns_extra = String::new();
        if !open_raw.contains("xmlns:v=") {
            ns_extra.push_str(r#" xmlns:v="urn:schemas-microsoft-com:vml""#);
        }
        if !open_raw.contains("xmlns:o=") {
            ns_extra.push_str(r#" xmlns:o="urn:schemas-microsoft-com:office:office""#);
        }
        if !ns_extra.is_empty() {
            if let Some(rel_gt) = open_raw.rfind('>') {
                let pos = open_sp.start + rel_gt;
                out = format!("{}{ns_extra}{}", &out[..pos], &out[pos..]);
            }
        }
    }

    verify_well_formed_xml(&out)?;
    Ok(Some(out))
}

fn sect_has_title_pg(children: &[SectChild]) -> bool {
    children.iter().any(|c| {
        c.name == "w:titlePg"
            && match attr_str(&c.attrs, "w:val") {
                Some(v) => !matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off"
                ),
                None => true,
            }
    })
}

fn find_sect_header_rid(children: &[SectChild], kind: HeaderFooterKind) -> Option<String> {
    children
        .iter()
        .find(|c| {
            c.name == "w:headerReference"
                && (attr_str(&c.attrs, "w:type") == Some(kind.as_w_type())
                    || (kind == HeaderFooterKind::Default
                        && attr_str(&c.attrs, "w:type").is_none()))
        })
        .and_then(|c| attr_str(&c.attrs, "r:id").map(str::to_string))
}

/// Creates, updates, or clears VML `PowerPlusWaterMarkObject1` watermarks in section headers,
/// including `first` (when `<w:titlePg/>` or a `first` header reference is present) and `even`
/// (when `word/settings.xml` enables `<w:evenAndOddHeaders/>` or an `even` header reference is
/// present), registering `word/headerN.xml`, `word/_rels/document.xml.rels`, `[Content_Types].xml`,
/// and `<w:headerReference>` in strict `CT_SectPr` rank order when needed.
pub fn apply_watermark(
    doc_xml: &str,
    rels_xml: &str,
    content_types_xml: &str,
    existing_part_names: &[String],
    part_contents: &BTreeMap<String, String>,
    spec: &WatermarkSpec,
) -> Result<WatermarkResult, ReviewError> {
    if !spec.clear && spec.text.trim().is_empty() {
        return Err(ReviewError::Edit(
            "watermark --text must be non-empty unless --clear is set".to_string(),
        ));
    }
    let norm_color = if spec.clear {
        "C0C0C0".to_string()
    } else {
        crate::format::normalize_color(&spec.color)?
    };

    let slots = find_body_section_slots(doc_xml)?;
    let target_indices: Vec<usize> = match spec.section {
        Some(idx) => {
            if idx >= slots.len() {
                return Err(ReviewError::Edit(format!(
                    "section index {idx} out of range (0..{})",
                    slots.len()
                )));
            }
            vec![idx]
        }
        None => (0..slots.len()).collect(),
    };

    let wm_para_xml = (!spec.clear).then(|| build_watermark_paragraph_xml(spec, &norm_color));
    let even_and_odd =
        settings_has_even_and_odd(part_contents.get("word/settings.xml").map(String::as_str));

    let mut cur_rels_xml = rels_xml.to_string();
    let mut rels_changed = false;
    let mut cur_ct_xml = content_types_xml.to_string();
    let mut ct_changed = false;
    let mut all_parts = existing_part_names.to_vec();
    let (mut rels_map, _) = parse_doc_rels_map(&cur_rels_xml)?;

    let mut doc_patches = PatchSet::new();
    let mut updated_parts: BTreeMap<String, String> = BTreeMap::new();
    let mut updated_header_parts: Vec<String> = Vec::new();
    let mut created_header_parts: Vec<String> = Vec::new();
    let mut sections_updated: Vec<usize> = Vec::new();

    for &sec_idx in &target_indices {
        let sect_slot = &slots[sec_idx];
        let existing_sect = sect_slot.span.slice(doc_xml);
        let (open_tag, mut children) = parse_sect_children(existing_sect)?;

        if spec.clear {
            let rids: Vec<String> = children
                .iter()
                .filter(|c| c.name == "w:headerReference")
                .filter_map(|c| attr_str(&c.attrs, "r:id").map(str::to_string))
                .collect();
            let mut sec_touched = false;
            for rid in rids {
                let Some(target) = rels_map.get(&rid) else {
                    continue;
                };
                let part_path = resolve_word_part_path(target);
                if updated_parts.contains_key(&part_path) {
                    sec_touched = true;
                    continue;
                }
                if let Some(prev_xml) = part_contents.get(&part_path) {
                    if let Some(cleaned) = upsert_watermark_in_header_xml(prev_xml, None)? {
                        updated_parts.insert(part_path.clone(), cleaned);
                        if !updated_header_parts.contains(&part_path) {
                            updated_header_parts.push(part_path);
                        }
                        sec_touched = true;
                    }
                }
            }
            if sec_touched {
                sections_updated.push(sec_idx);
            }
            continue;
        }

        let Some(wm) = wm_para_xml.as_deref() else {
            continue;
        };
        let mut target_kinds = vec![HeaderFooterKind::Default];
        if sect_has_title_pg(&children)
            || find_sect_header_rid(&children, HeaderFooterKind::First).is_some()
        {
            target_kinds.push(HeaderFooterKind::First);
        }
        if even_and_odd || find_sect_header_rid(&children, HeaderFooterKind::Even).is_some() {
            target_kinds.push(HeaderFooterKind::Even);
        }

        let mut sect_changed = false;
        let mut sec_touched = false;

        for kind in target_kinds {
            if let Some(rid) = find_sect_header_rid(&children, kind) {
                let part_path = rels_map
                    .get(&rid)
                    .map(|t| resolve_word_part_path(t))
                    .ok_or_else(|| {
                        ReviewError::Edit(format!(
                            "section {sec_idx} references missing relationship '{rid}'"
                        ))
                    })?;
                if !updated_parts.contains_key(&part_path) {
                    let next_xml = if let Some(prev_xml) = part_contents.get(&part_path) {
                        upsert_watermark_in_header_xml(prev_xml, Some(wm))?
                            .unwrap_or_else(|| prev_xml.clone())
                    } else {
                        wrap_new_watermark_header_xml(wm)?
                    };
                    updated_parts.insert(part_path.clone(), next_xml);
                    if !updated_header_parts.contains(&part_path) {
                        updated_header_parts.push(part_path.clone());
                    }
                }
                let (new_ct, changed) = ensure_hf_in_content_types(
                    &cur_ct_xml,
                    &part_path,
                    HeaderFooterSlot::Header.content_type(),
                )?;
                if changed {
                    cur_ct_xml = new_ct;
                    ct_changed = true;
                }
                sec_touched = true;
            } else {
                let (rel_target, full_path) =
                    allocate_next_hf_part_name(HeaderFooterSlot::Header, &all_parts, &rels_map);
                let (next_rels, new_rid) = append_hf_relationship(
                    &cur_rels_xml,
                    HeaderFooterSlot::Header.rel_type(),
                    &rel_target,
                )?;
                cur_rels_xml = next_rels;
                rels_changed = true;
                rels_map.insert(new_rid.clone(), rel_target);
                all_parts.push(full_path.clone());

                let (new_ct, changed) = ensure_hf_in_content_types(
                    &cur_ct_xml,
                    &full_path,
                    HeaderFooterSlot::Header.content_type(),
                )?;
                if changed {
                    cur_ct_xml = new_ct;
                    ct_changed = true;
                }

                let new_hdr_xml = wrap_new_watermark_header_xml(wm)?;
                updated_parts.insert(full_path.clone(), new_hdr_xml);
                if !updated_header_parts.contains(&full_path) {
                    updated_header_parts.push(full_path.clone());
                }
                created_header_parts.push(full_path);

                upsert_sect_hf_ref(&mut children, HeaderFooterSlot::Header, kind, &new_rid);
                sect_changed = true;
                sec_touched = true;
            }
        }

        if sect_changed {
            let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
            doc_patches.replace(sect_slot.span, format!("{open_tag}{inner}</w:sectPr>"));
        }
        if sec_touched {
            sections_updated.push(sec_idx);
        }
    }

    let updated_doc_xml = if doc_patches.is_empty() {
        None
    } else {
        let out = doc_patches.apply(doc_xml)?;
        verify_well_formed_xml(&out)?;
        Some(out)
    };

    Ok(WatermarkResult {
        cleared: spec.clear,
        sections_updated,
        updated_header_parts,
        created_header_parts,
        updated_doc_xml,
        updated_parts,
        updated_content_types_xml: ct_changed.then_some(cur_ct_xml),
        updated_rels_xml: rels_changed.then_some(cur_rels_xml),
    })
}

/// Sets or clears `<w:pgBorders>` on target section(s) in strict ECMA-376 `CT_SectPr` rank order.
pub fn set_page_border(
    doc_xml: &str,
    spec: &PageBorderSpec,
) -> Result<PageBorderResult, ReviewError> {
    if !spec.clear {
        if spec.sz == 0 || spec.sz > 96 {
            return Err(ReviewError::Edit(format!(
                "page border --sz must be 1..=96 (eighth-points), got {}",
                spec.sz
            )));
        }
        if spec.space > 31 {
            return Err(ReviewError::Edit(format!(
                "page border --space must be 0..=31 pt per OOXML spec, got {}",
                spec.space
            )));
        }
    }

    let norm_color = if spec.clear {
        "000000".to_string()
    } else if spec.color.trim().eq_ignore_ascii_case("auto") {
        "auto".to_string()
    } else {
        crate::format::normalize_color(&spec.color)?
    };
    let offset_from = match spec
        .offset_from
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("page") => "page",
        Some("text") => "text",
        Some(other) => {
            return Err(ReviewError::Edit(format!(
                "unsupported page border offsetFrom '{other}' (expected page|text)"
            )));
        }
    };

    let slots = find_body_section_slots(doc_xml)?;
    let target_indices: Vec<usize> = match spec.section {
        Some(idx) => {
            if idx >= slots.len() {
                return Err(ReviewError::Edit(format!(
                    "section index {idx} out of range (0..{})",
                    slots.len()
                )));
            }
            vec![idx]
        }
        None => (0..slots.len()).collect(),
    };

    let style_val = spec.style.as_w_val();
    let borders_xml = format!(
        concat!(
            r#"<w:pgBorders w:offsetFrom="{offset}">"#,
            r#"<w:top w:val="{val}" w:sz="{sz}" w:space="{sp}" w:color="{col}"/>"#,
            r#"<w:left w:val="{val}" w:sz="{sz}" w:space="{sp}" w:color="{col}"/>"#,
            r#"<w:bottom w:val="{val}" w:sz="{sz}" w:space="{sp}" w:color="{col}"/>"#,
            r#"<w:right w:val="{val}" w:sz="{sz}" w:space="{sp}" w:color="{col}"/>"#,
            r#"</w:pgBorders>"#,
        ),
        offset = offset_from,
        val = style_val,
        sz = spec.sz,
        sp = spec.space,
        col = norm_color,
    );

    let mut patches = PatchSet::new();
    let mut sections_updated = Vec::new();
    for &sec_idx in &target_indices {
        let slot = &slots[sec_idx];
        let existing_sect = slot.span.slice(doc_xml);
        let (open_tag, mut children) = parse_sect_children(existing_sect)?;
        if spec.clear {
            let prev_len = children.len();
            children.retain(|c| c.name != "w:pgBorders");
            if children.len() == prev_len {
                continue;
            }
        } else {
            children.retain(|c| c.name != "w:pgBorders");
            children.push(SectChild {
                name: "w:pgBorders".to_string(),
                attrs: vec![("w:offsetFrom".to_string(), offset_from.to_string())],
                raw_xml: borders_xml.clone(),
            });
            children.sort_by_key(|c| sect_child_rank(&c.name));
        }
        let inner: String = children.into_iter().map(|c| c.raw_xml).collect();
        patches.replace(slot.span, format!("{open_tag}{inner}</w:sectPr>"));
        sections_updated.push(sec_idx);
    }

    let updated_doc_xml = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };
    verify_well_formed_xml(&updated_doc_xml)?;
    DocumentIndex::parse(&updated_doc_xml)?;

    Ok(PageBorderResult {
        cleared: spec.clear,
        sections_updated,
        updated_doc_xml,
    })
}

/// Per-section pagination and header/footer continuity metadata extracted from `<w:sectPr>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionContinuityInfo {
    pub section_idx: usize,
    pub is_body_trailing: bool,
    pub para_idx: Option<usize>,
    pub orientation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_type: Option<String>,
    pub title_pg: bool,
    pub has_pg_num_type: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit_page_num_format: Option<String>,
    pub effective_page_num_format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_num_start: Option<u32>,
    pub header_kinds: Vec<HeaderFooterKind>,
    pub footer_kinds: Vec<HeaderFooterKind>,
}

/// Multi-section page numbering continuity or link-to-previous finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageNumberContinuityIssue {
    pub code: String,
    pub section_idx: usize,
    pub para_idx: Option<usize>,
    pub message: String,
    pub snippet: String,
}

fn is_roman_page_format(fmt: &str) -> bool {
    fmt.eq_ignore_ascii_case("lowerRoman") || fmt.eq_ignore_ascii_case("upperRoman")
}

fn is_arabic_page_format(fmt: &str) -> bool {
    fmt.eq_ignore_ascii_case("decimal")
}

fn has_inheritable_hf_ref(sec: &SectionContinuityInfo) -> bool {
    sec.header_kinds
        .iter()
        .any(|k| *k != HeaderFooterKind::First)
        || sec
            .footer_kinds
            .iter()
            .any(|k| *k != HeaderFooterKind::First)
}

fn collect_section_continuity_from_slots(
    doc_xml: &str,
    slots: &[SectPrSlot],
) -> Result<Vec<(SectionContinuityInfo, String)>, ReviewError> {
    let mut out = Vec::with_capacity(slots.len());
    let mut prev_effective_fmt = "decimal".to_string();

    for (section_idx, slot) in slots.iter().enumerate() {
        let sect_xml = slot.span.slice(doc_xml);
        let (_, children) = parse_sect_children(sect_xml)?;

        let mut width_twips = None;
        let mut height_twips = None;
        let mut orient_attr: Option<String> = None;
        let mut section_type = None;
        let mut title_pg = false;
        let mut has_pg_num_type = false;
        let mut explicit_page_num_format = None;
        let mut page_num_start = None;
        let mut pg_num_raw: Option<String> = None;
        let mut header_kinds = Vec::new();
        let mut footer_kinds = Vec::new();

        for child in &children {
            match child.name.as_str() {
                "w:type" => {
                    section_type = attr_str(&child.attrs, "w:val").map(str::to_string);
                }
                "w:pgSz" => {
                    width_twips = attr_u32(&child.attrs, "w:w");
                    height_twips = attr_u32(&child.attrs, "w:h");
                    orient_attr = attr_str(&child.attrs, "w:orient").map(str::to_string);
                }
                "w:titlePg" => {
                    title_pg = match attr_str(&child.attrs, "w:val") {
                        Some(v) => !matches!(
                            v.trim().to_ascii_lowercase().as_str(),
                            "0" | "false" | "off"
                        ),
                        None => true,
                    };
                }
                "w:pgNumType" => {
                    has_pg_num_type = true;
                    explicit_page_num_format = attr_str(&child.attrs, "w:fmt").map(str::to_string);
                    page_num_start = attr_u32(&child.attrs, "w:start");
                    pg_num_raw = Some(child.raw_xml.clone());
                }
                "w:headerReference" => {
                    let kind = attr_str(&child.attrs, "w:type")
                        .and_then(|t| HeaderFooterKind::parse(t).ok())
                        .unwrap_or(HeaderFooterKind::Default);
                    if !header_kinds.contains(&kind) {
                        header_kinds.push(kind);
                    }
                }
                "w:footerReference" => {
                    let kind = attr_str(&child.attrs, "w:type")
                        .and_then(|t| HeaderFooterKind::parse(t).ok())
                        .unwrap_or(HeaderFooterKind::Default);
                    if !footer_kinds.contains(&kind) {
                        footer_kinds.push(kind);
                    }
                }
                _ => {}
            }
        }

        let is_landscape = orient_attr
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("landscape"))
            || matches!((width_twips, height_twips), (Some(w), Some(h)) if w > h);

        let effective_page_num_format = explicit_page_num_format
            .clone()
            .unwrap_or_else(|| prev_effective_fmt.clone());
        prev_effective_fmt = effective_page_num_format.clone();

        let snippet = pg_num_raw.unwrap_or_else(|| sect_xml.chars().take(100).collect());

        out.push((
            SectionContinuityInfo {
                section_idx,
                is_body_trailing: slot.is_body_trailing,
                para_idx: slot.para_idx,
                orientation: if is_landscape {
                    "landscape".to_string()
                } else {
                    "portrait".to_string()
                },
                section_type,
                title_pg,
                has_pg_num_type,
                explicit_page_num_format,
                effective_page_num_format,
                page_num_start,
                header_kinds,
                footer_kinds,
            },
            snippet,
        ));
    }

    Ok(out)
}

/// Inspects all body sections in document order with resolved page numbering formats
/// and declared `<w:headerReference>` / `<w:footerReference>` variants.
pub fn inspect_section_continuity(
    doc_xml: &str,
) -> Result<Vec<SectionContinuityInfo>, ReviewError> {
    let slots = find_body_section_slots(doc_xml)?;
    Ok(collect_section_continuity_from_slots(doc_xml, &slots)?
        .into_iter()
        .map(|(info, _)| info)
        .collect())
}

/// Audits multi-section `<w:pgNumType>` continuity and suspected unintentional
/// `link-to-previous` header/footer inheritance across sections:
///
/// - **`PAG_RESTART_CONTINUITY`**:
///   1. Switching from Roman front-matter (`lowerRoman`/`upperRoman`) to `w:fmt="decimal"`
///      without `w:start="1"` (pages continue from front-matter instead of starting at 1).
///   2. Setting `w:start="1"` immediately after Roman front-matter without `w:fmt="decimal"`
///      (inherited format keeps numbering in Roman numerals).
///   3. Restarting Arabic numbering at `w:start="1"` in a mid-body section after an earlier
///      numbered Arabic body section (unnumbered cover pages at section 0 without
///      default/even headers/footers or `w:start` are treated as front-matter).
/// - **`PAG_SECTION_LINK`**:
///   - After an earlier section defines an inheritable (`default`/`even`) header or footer,
///     a subsequent section changes orientation or restarts/changes `<w:pgNumType>` while
///     defining no `<w:headerReference>` or `<w:footerReference>` override (silently
///     inheriting the prior section's headers/footers via `link-to-previous`).
pub fn audit_section_page_numbering(
    doc_xml: &str,
) -> Result<Vec<PageNumberContinuityIssue>, ReviewError> {
    let slots = find_body_section_slots(doc_xml)?;
    audit_section_page_numbering_with_slots(doc_xml, &slots)
}

pub(crate) fn audit_section_page_numbering_with_slots(
    doc_xml: &str,
    slots: &[SectPrSlot],
) -> Result<Vec<PageNumberContinuityIssue>, ReviewError> {
    let entries = collect_section_continuity_from_slots(doc_xml, slots)?;
    if entries.len() <= 1 {
        return Ok(Vec::new());
    }

    let mut findings = Vec::new();
    let mut seen_numbered_arabic_body = false;
    let mut chain_has_inheritable_hf = false;

    for (idx, (sec, snippet)) in entries.iter().enumerate() {
        if idx > 0 {
            let prev = &entries[idx - 1].0;
            let prev_is_roman = is_roman_page_format(&prev.effective_page_num_format);
            let cur_is_arabic = is_arabic_page_format(&sec.effective_page_num_format);
            let cur_explicit = sec.explicit_page_num_format.as_deref();

            if prev_is_roman {
                if cur_explicit.is_some_and(is_arabic_page_format) && sec.page_num_start.is_none() {
                    findings.push(PageNumberContinuityIssue {
                        code: "PAG_RESTART_CONTINUITY".to_string(),
                        section_idx: idx,
                        para_idx: sec.para_idx,
                        message: format!(
                            "section {idx} switches page numbering from {} to decimal without w:start=\"1\" (pages continue from front-matter instead of starting at 1)",
                            prev.effective_page_num_format
                        ),
                        snippet: snippet.clone(),
                    });
                } else if sec.page_num_start == Some(1) && cur_explicit.is_none() {
                    findings.push(PageNumberContinuityIssue {
                        code: "PAG_RESTART_CONTINUITY".to_string(),
                        section_idx: idx,
                        para_idx: sec.para_idx,
                        message: format!(
                            "section {idx} sets w:start=\"1\" after {} front-matter without w:fmt=\"decimal\" (page numbers remain Roman numerals instead of switching to Arabic)",
                            prev.effective_page_num_format
                        ),
                        snippet: snippet.clone(),
                    });
                }
            } else if cur_is_arabic && sec.page_num_start == Some(1) && seen_numbered_arabic_body {
                findings.push(PageNumberContinuityIssue {
                    code: "PAG_RESTART_CONTINUITY".to_string(),
                    section_idx: idx,
                    para_idx: sec.para_idx,
                    message: format!(
                        "section {idx} restarts Arabic page numbering at 1 (w:start=\"1\") after an earlier numbered body section; omit w:start to continue numbering"
                    ),
                    snippet: snippet.clone(),
                });
            }

            let defines_hf_override = !sec.header_kinds.is_empty() || !sec.footer_kinds.is_empty();
            let orientation_changed = sec.orientation != prev.orientation;
            let numbering_role_changed = sec.page_num_start.is_some()
                || !sec
                    .effective_page_num_format
                    .eq_ignore_ascii_case(&prev.effective_page_num_format);

            if chain_has_inheritable_hf
                && !defines_hf_override
                && (orientation_changed || numbering_role_changed)
            {
                let reason = if orientation_changed && numbering_role_changed {
                    "changes orientation and <w:pgNumType> without overriding headers or footers (inherits previous section via link-to-previous)".to_string()
                } else if orientation_changed {
                    format!(
                        "changes orientation ({} -> {}) without overriding headers or footers (inherits previous section via link-to-previous)",
                        prev.orientation, sec.orientation
                    )
                } else {
                    "restarts or changes <w:pgNumType> without overriding headers or footers (inherits previous section via link-to-previous)".to_string()
                };
                findings.push(PageNumberContinuityIssue {
                    code: "PAG_SECTION_LINK".to_string(),
                    section_idx: idx,
                    para_idx: sec.para_idx,
                    message: format!("section {idx} {reason}"),
                    snippet: snippet.clone(),
                });
            }
        }

        if is_arabic_page_format(&sec.effective_page_num_format)
            && (idx > 0 || has_inheritable_hf_ref(sec) || sec.page_num_start.is_some())
        {
            seen_numbered_arabic_body = true;
        }
        if has_inheritable_hf_ref(sec) {
            chain_has_inheritable_hf = true;
        }
    }

    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DOC: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:r><w:t>Intro text</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Wide table caption</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:p><w:r><w:t>Conclusion</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:headerReference w:type="default" r:id="rId4"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="851" w:footer="992" w:gutter="0"/><w:cols w:space="425"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );

    #[test]
    fn lists_sections_wraps_landscape_range_and_inserts_page_break() {
        let s0 = list_sections(SAMPLE_DOC).unwrap();
        assert_eq!(s0.len(), 1);
        assert!(s0[0].is_body_trailing);
        assert_eq!(s0[0].orientation, "portrait");
        assert_eq!(s0[0].width_twips, Some(11906));
        assert_eq!(s0[0].height_twips, Some(16838));

        let with_break = insert_page_break(SAMPLE_DOC, &ParaSelector::Index(0)).unwrap();
        assert!(with_break.contains(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#));

        // Wrap p1..p2 (Wide table caption + table cell paragraph) as landscape section.
        let land = wrap_range_as_landscape_section(
            SAMPLE_DOC,
            &ParaSelector::Index(1),
            &ParaSelector::Index(2),
        )
        .unwrap();
        let sections = list_sections(&land).unwrap();
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0].orientation, "portrait");
        assert!(!sections[0].is_body_trailing);
        assert_eq!(sections[1].orientation, "landscape");
        assert_eq!(sections[1].width_twips, Some(16838));
        assert_eq!(sections[1].height_twips, Some(11906));
        assert!(!sections[1].is_body_trailing);
        assert_eq!(sections[2].orientation, "portrait");
        assert!(sections[2].is_body_trailing);
        assert!(land.contains(r#"<w:headerReference w:type="default" r:id="rId4"/>"#));
    }

    #[test]
    fn sets_section_page_numbers_and_title_pg_in_ecma376_order() {
        let land = wrap_range_as_landscape_section(
            SAMPLE_DOC,
            &ParaSelector::Index(1),
            &ParaSelector::Index(2),
        )
        .unwrap();

        let updated = set_section_page_numbers(
            &land,
            0,
            Some(PageNumberFormat::LowerRoman),
            Some(1),
            Some(true),
        )
        .unwrap();
        let updated = set_section_page_numbers(
            &updated,
            1,
            Some(PageNumberFormat::Decimal),
            Some(1),
            Some(false),
        )
        .unwrap();

        let secs = list_sections(&updated).unwrap();
        assert_eq!(secs[0].page_num_format.as_deref(), Some("lowerRoman"));
        assert_eq!(secs[0].page_num_start, Some(1));
        assert!(secs[0].title_pg);
        assert_eq!(secs[1].page_num_format.as_deref(), Some("decimal"));
        assert_eq!(secs[1].page_num_start, Some(1));
        assert!(!secs[1].title_pg);

        // Verify ECMA-376 child ordering: pgMar < pgNumType < cols < titlePg < docGrid
        let pg_mar_pos = updated.find("<w:pgMar").unwrap();
        let pg_num_pos = updated.find("<w:pgNumType").unwrap();
        let cols_pos = updated.find("<w:cols").unwrap();
        let title_pg_pos = updated.find("<w:titlePg").unwrap();
        let doc_grid_pos = updated.find("<w:docGrid").unwrap();
        assert!(pg_mar_pos < pg_num_pos);
        assert!(pg_num_pos < cols_pos);
        assert!(cols_pos < title_pg_pos);
        assert!(title_pg_pos < doc_grid_pos);
    }

    #[test]
    fn lists_sets_and_unlinks_per_section_headers_and_footers() {
        let ct_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let rels_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/></Relationships>"#;
        let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="420"/><w:compat/></w:settings>"#;

        let doc_no_hdr = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:r><w:t>Section 0 text</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Section 1 text</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );

        // 1. Set default header on single section with STYLEREF + alignment.
        let mut parts = BTreeMap::new();
        let mut part_names = vec![
            "word/document.xml".to_string(),
            "word/settings.xml".to_string(),
        ];
        let r1 = set_header_footer(
            doc_no_hdr,
            rels_xml,
            ct_xml,
            Some(settings_xml),
            &part_names,
            &parts,
            0,
            HeaderFooterSlot::Header,
            HeaderFooterKind::Default,
            &SetHeaderFooterSpec {
                text: Some("Running {{STYLEREF:Heading 1}}".to_string()),
                align: Some(AlignKind::Right),
                page_num: true,
                num_pages: false,
                style_ref: None,
                title_pg: None,
                even_and_odd: None,
            },
        )
        .unwrap();
        assert!(r1.created_new_part);
        assert_eq!(r1.part_path, "word/header1.xml");
        assert!(r1.updated_part_xml.contains(r#"STYLEREF "Heading 1""#));
        assert!(r1.updated_part_xml.contains(" PAGE "));
        assert!(!r1.updated_part_xml.contains("w:dirty"));
        assert!(r1.updated_part_xml.contains(r#"<w:jc w:val="right"/>"#));
        let rels1 = r1.updated_rels_xml.unwrap();
        let ct1 = r1.updated_content_types_xml.unwrap();
        assert!(ct1.contains("/word/header1.xml"));
        parts.insert(r1.part_path.clone(), r1.updated_part_xml.clone());
        part_names.push(r1.part_path.clone());

        // Check ECMA-376 child ordering in sectPr: headerReference < pgSz < pgMar
        let href_pos = r1.updated_doc_xml.find("<w:headerReference").unwrap();
        let pgsz_pos = r1.updated_doc_xml.find("<w:pgSz").unwrap();
        assert!(href_pos < pgsz_pos);

        // 2. Split into 2 sections (both now share rId2 -> word/header1.xml).
        let doc2 = wrap_range_as_landscape_section(
            &r1.updated_doc_xml,
            &ParaSelector::Index(1),
            &ParaSelector::Index(1),
        )
        .unwrap();
        let list1 = list_headers_footers(&doc2, Some(&rels1), Some(settings_xml), &parts).unwrap();
        assert_eq!(list1.sections.len(), 2);
        assert!(list1.sections[0].headers[0].shared);
        assert_eq!(list1.sections[0].headers[0].shared_sections, vec![1]);
        assert!(list1.sections[1].headers[0].shared);
        assert_eq!(list1.sections[1].headers[0].shared_sections, vec![0]);

        // 3. Unlink section 1 header -> clones to word/header2.xml, leaving section 0 untouched.
        let unlinked = unlink_header_footer(
            &doc2,
            &rels1,
            &ct1,
            Some(settings_xml),
            &part_names,
            &parts,
            1,
            HeaderFooterSlot::Header,
            HeaderFooterKind::Default,
        )
        .unwrap();
        assert_eq!(unlinked.new_part_path, "word/header2.xml");
        assert_ne!(unlinked.new_r_id, r1.r_id);
        let rels2 = unlinked.updated_rels_xml.unwrap();
        let ct2 = unlinked.updated_content_types_xml.unwrap();
        parts.insert(
            unlinked.new_part_path.clone(),
            unlinked.new_part_xml.clone(),
        );
        part_names.push(unlinked.new_part_path.clone());

        // 4. Edit section 1 header after unlink and verify section 0's header1.xml is unchanged.
        let r2 = set_header_footer(
            &unlinked.updated_doc_xml,
            &rels2,
            &ct2,
            Some(settings_xml),
            &part_names,
            &parts,
            1,
            HeaderFooterSlot::Header,
            HeaderFooterKind::Default,
            &SetHeaderFooterSpec {
                text: Some("Landscape Table Section".to_string()),
                align: Some(AlignKind::Center),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!r2.created_new_part);
        assert_eq!(r2.part_path, "word/header2.xml");
        parts.insert(r2.part_path.clone(), r2.updated_part_xml.clone());

        let list2 = list_headers_footers(
            &r2.updated_doc_xml,
            Some(&rels2),
            Some(settings_xml),
            &parts,
        )
        .unwrap();
        assert!(!list2.sections[0].headers[0].shared);
        assert!(!list2.sections[1].headers[0].shared);
        assert!(
            list2.sections[0].headers[0]
                .text_preview
                .as_deref()
                .unwrap()
                .contains("Running")
        );
        assert_eq!(
            list2.sections[1].headers[0].text_preview.as_deref(),
            Some("Landscape Table Section")
        );

        // 5. Set first-page and even-page footers -> enables titlePg and settings.xml evenAndOddHeaders.
        let f_first = set_header_footer(
            &r2.updated_doc_xml,
            &rels2,
            &ct2,
            Some(settings_xml),
            &part_names,
            &parts,
            0,
            HeaderFooterSlot::Footer,
            HeaderFooterKind::First,
            &SetHeaderFooterSpec {
                text: Some("First Page Footer".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(f_first.title_pg_enabled);
        let rels3 = f_first.updated_rels_xml.unwrap();
        let ct3 = f_first.updated_content_types_xml.unwrap();
        parts.insert(f_first.part_path.clone(), f_first.updated_part_xml.clone());
        part_names.push(f_first.part_path.clone());

        let f_even = set_header_footer(
            &f_first.updated_doc_xml,
            &rels3,
            &ct3,
            Some(settings_xml),
            &part_names,
            &parts,
            0,
            HeaderFooterSlot::Footer,
            HeaderFooterKind::Even,
            &SetHeaderFooterSpec {
                page_num: true,
                num_pages: true,
                align: Some(AlignKind::Left),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(f_even.even_and_odd_enabled);
        let s_out = f_even.updated_settings_xml.unwrap();
        assert!(s_out.contains("<w:evenAndOddHeaders/>"));
        assert!(s_out.find("<w:evenAndOddHeaders/>").unwrap() < s_out.find("<w:compat/>").unwrap());
    }

    #[test]
    fn insert_section_break_handles_all_kinds_and_section_scoped_columns() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Left col</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Right col</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:headerReference w:type="default" r:id="rId5"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );

        let d1 = insert_section_break(
            doc,
            &ParaSelector::from_args(Some("p0"), None).unwrap(),
            SectionBreakKind::Continuous,
        )
        .unwrap();
        let sections1 = list_sections(&d1).unwrap();
        assert_eq!(sections1.len(), 2);
        assert_eq!(sections1[0].section_type, None);
        assert_eq!(sections1[1].section_type.as_deref(), Some("continuous"));

        // Verify strict CT_SectPr rank order in section 1: headerReference < type < pgSz < pgMar < docGrid
        let body_sect_start = d1.rfind("<w:sectPr>").unwrap();
        let body_sect = &d1[body_sect_start..];
        assert!(body_sect.find("<w:headerReference").unwrap() < body_sect.find("<w:type").unwrap());
        assert!(body_sect.find("<w:type").unwrap() < body_sect.find("<w:pgSz").unwrap());
        assert!(body_sect.find("<w:pgSz").unwrap() < body_sect.find("<w:pgMar").unwrap());

        // Apply 2 columns ONLY to section 1 (leaving section 0 single-column).
        let (d2, rep) = update_section_layout(
            &d1,
            Some(1),
            &PageLayoutSpec {
                columns: Some(2),
                col_space_twips: Some(480),
                col_sep: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 1);
        let sections2 = list_sections(&d2).unwrap();
        assert_eq!(sections2[0].columns, None);
        assert_eq!(sections2[1].columns, Some(2));
        assert_eq!(sections2[1].col_space_twips, Some(480));
        assert_eq!(sections2[1].col_sep, Some(true));

        // Insert a column break after p2 ("Left col", shifted by the inserted break paragraph p1).
        let d3 = insert_section_break(
            &d2,
            &ParaSelector::from_args(None, Some("Left col")).unwrap(),
            SectionBreakKind::Column,
        )
        .unwrap();
        assert!(d3.contains(r#"<w:p><w:r><w:br w:type="column"/></w:r></w:p>"#));

        // Verify even, odd, page, and next-page section break kinds.
        let d_even = insert_section_break(
            doc,
            &ParaSelector::from_args(Some("p0"), None).unwrap(),
            SectionBreakKind::Even,
        )
        .unwrap();
        assert_eq!(
            list_sections(&d_even).unwrap()[1].section_type.as_deref(),
            Some("evenPage")
        );

        let d_odd = insert_section_break(
            doc,
            &ParaSelector::from_args(Some("p0"), None).unwrap(),
            SectionBreakKind::Odd,
        )
        .unwrap();
        assert_eq!(
            list_sections(&d_odd).unwrap()[1].section_type.as_deref(),
            Some("oddPage")
        );

        let d_next = insert_section_break(
            doc,
            &ParaSelector::from_args(Some("p0"), None).unwrap(),
            SectionBreakKind::NextPage,
        )
        .unwrap();
        assert_eq!(
            list_sections(&d_next).unwrap()[1].section_type.as_deref(),
            Some("nextPage")
        );

        let d_page = insert_section_break(
            doc,
            &ParaSelector::from_args(Some("p0"), None).unwrap(),
            SectionBreakKind::Page,
        )
        .unwrap();
        assert!(d_page.contains(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#));

        assert!(update_section_layout(&d1, Some(9), &PageLayoutSpec::default()).is_err());
    }

    #[test]
    fn sets_note_props_on_section_and_settings_in_strict_ecma376_order() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:r><w:t>Sec 1</w:t></w:r><w:pPr><w:sectPr><w:headerReference w:type="default" r:id="rId4"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Sec 2</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:headerReference w:type="default" r:id="rId5"/><w:type w:val="nextPage"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );

        let sec_res = set_note_props(
            doc,
            None,
            &NotePropsSpec {
                kind: NoteKind::Footnote,
                section_idx: Some(1),
                restart: Some(NoteRestart::EachSect),
                num_fmt: Some(NoteNumberFormat::LowerRoman),
                num_start: Some(1),
            },
        )
        .unwrap();
        let d1 = sec_res.updated_doc_xml.as_deref().unwrap();
        let body_sect = &d1[d1.rfind("<w:sectPr>").unwrap()..];
        assert!(body_sect.contains(r#"<w:footnotePr><w:numFmt w:val="lowerRoman"/><w:numStart w:val="1"/><w:numRestart w:val="eachSect"/></w:footnotePr>"#));
        assert!(
            body_sect.find("<w:headerReference").unwrap()
                < body_sect.find("<w:footnotePr>").unwrap()
        );
        assert!(body_sect.find("<w:footnotePr>").unwrap() < body_sect.find("<w:type").unwrap());

        // Settings update preserves existing <w:pos> and separator refs while honoring CT_Settings order.
        let settings = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/><w:endnotePr><w:pos w:val="sectEnd"/><w:endnote w:id="-1"/></w:endnotePr><w:compat/></w:settings>"#;
        let st_res = set_note_props(
            doc,
            Some(settings),
            &NotePropsSpec {
                kind: NoteKind::Endnote,
                section_idx: None,
                restart: Some(NoteRestart::EachSect),
                num_fmt: Some(NoteNumberFormat::UpperRoman),
                num_start: Some(5),
            },
        )
        .unwrap();
        let s1 = st_res.updated_settings_xml.as_deref().unwrap();
        assert!(s1.contains(r#"<w:endnotePr><w:pos w:val="sectEnd"/><w:numFmt w:val="upperRoman"/><w:numStart w:val="5"/><w:numRestart w:val="eachSect"/><w:endnote w:id="-1"/></w:endnotePr>"#));
        assert!(s1.find("<w:updateFields").unwrap() < s1.find("<w:endnotePr>").unwrap());
        assert!(s1.find("<w:endnotePr>").unwrap() < s1.find("<w:compat/>").unwrap());

        // Insert footnotePr into settings before existing endnotePr and create settings from None.
        let st_fn = set_note_props(
            doc,
            Some(s1),
            &NotePropsSpec {
                kind: NoteKind::Footnote,
                section_idx: None,
                restart: Some(NoteRestart::EachPage),
                num_fmt: None,
                num_start: None,
            },
        )
        .unwrap();
        let s2 = st_fn.updated_settings_xml.as_deref().unwrap();
        assert!(s2.find("<w:footnotePr>").unwrap() < s2.find("<w:endnotePr>").unwrap());

        let created = set_note_props(
            doc,
            None,
            &NotePropsSpec {
                kind: NoteKind::Footnote,
                section_idx: None,
                restart: Some(NoteRestart::Continuous),
                num_fmt: Some(NoteNumberFormat::Chicago),
                num_start: None,
            },
        )
        .unwrap();
        let s3 = created.updated_settings_xml.as_deref().unwrap();
        assert!(s3.contains(r#"<w:numFmt w:val="chicago"/>"#));
        assert!(s3.contains(r#"<w:numRestart w:val="continuous"/>"#));
    }

    #[test]
    fn watermark_and_page_border_maintain_ecma376_order_and_clear_cleanly() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:r><w:t>Main paragraph.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

        // 1. Set VML watermark -> creates word/header1.xml + rels + Content_Types + headerReference
        let wm1 = apply_watermark(
            doc,
            rels,
            ct,
            &["word/document.xml".to_string()],
            &BTreeMap::new(),
            &WatermarkSpec {
                text: "CONFIDENTIAL".to_string(),
                color: "C0C0C0".to_string(),
                angle: -45,
                font: "Times New Roman".to_string(),
                size_pt: 0,
                clear: false,
                section: None,
            },
        )
        .unwrap();
        assert_eq!(wm1.created_header_parts, vec!["word/header1.xml"]);
        let doc1 = wm1.updated_doc_xml.as_deref().unwrap();
        let hdr1 = wm1.updated_parts.get("word/header1.xml").unwrap();
        assert!(hdr1.contains("PowerPlusWaterMarkObject1"));
        assert!(hdr1.contains(r#"string="CONFIDENTIAL""#));
        assert!(hdr1.contains(r#"rotation:-45"#));
        assert!(hdr1.contains(r##"fillcolor="#C0C0C0""##));
        assert!(hdr1.contains(r#"xmlns:v="urn:schemas-microsoft-com:vml""#));
        assert!(hdr1.contains(r#"xmlns:o="urn:schemas-microsoft-com:office:office""#));
        assert!(doc1.find("<w:headerReference").unwrap() < doc1.find("<w:pgSz").unwrap());
        assert!(
            wm1.updated_rels_xml
                .as_deref()
                .unwrap()
                .contains("header1.xml")
        );
        assert!(
            wm1.updated_content_types_xml
                .as_deref()
                .unwrap()
                .contains("/word/header1.xml")
        );

        // 2. Existing header text is preserved when updating watermark, then cleared cleanly
        let existing_hdr = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Running Title</w:t></w:r></w:p></w:hdr>"#,
        );
        let mut parts2 = BTreeMap::new();
        parts2.insert("word/header1.xml".to_string(), existing_hdr.to_string());
        let wm2 = apply_watermark(
            doc1,
            wm1.updated_rels_xml.as_deref().unwrap(),
            wm1.updated_content_types_xml.as_deref().unwrap(),
            &[
                "word/document.xml".to_string(),
                "word/header1.xml".to_string(),
            ],
            &parts2,
            &WatermarkSpec {
                text: "DRAFT v2".to_string(),
                color: "#808080".to_string(),
                angle: 0,
                font: "Georgia".to_string(),
                size_pt: 54,
                clear: false,
                section: None,
            },
        )
        .unwrap();
        let hdr2 = wm2.updated_parts.get("word/header1.xml").unwrap();
        assert!(hdr2.contains("Running Title"));
        assert!(hdr2.contains(r#"string="DRAFT v2""#));
        assert!(hdr2.contains("font-size:54pt"));

        let wm_clear = apply_watermark(
            doc1,
            wm1.updated_rels_xml.as_deref().unwrap(),
            wm1.updated_content_types_xml.as_deref().unwrap(),
            &[
                "word/document.xml".to_string(),
                "word/header1.xml".to_string(),
            ],
            &wm2.updated_parts,
            &WatermarkSpec {
                text: String::new(),
                color: String::new(),
                angle: -45,
                font: String::new(),
                size_pt: 0,
                clear: true,
                section: None,
            },
        )
        .unwrap();
        let hdr_cleared = wm_clear.updated_parts.get("word/header1.xml").unwrap();
        assert!(!hdr_cleared.contains("PowerPlusWaterMarkObject"));
        assert!(hdr_cleared.contains("Running Title"));

        // 3. Set and clear <w:pgBorders> in strict CT_SectPr order: headerReference < pgSz < pgMar < pgBorders < docGrid
        let pb_set = set_page_border(
            doc1,
            &PageBorderSpec {
                style: PageBorderStyle::Double,
                color: "1B365D".to_string(),
                sz: 12,
                space: 24,
                offset_from: Some("page".to_string()),
                clear: false,
                section: Some(0),
            },
        )
        .unwrap();
        let d_pb = &pb_set.updated_doc_xml;
        assert!(d_pb.contains(r#"<w:pgBorders w:offsetFrom="page">"#));
        assert!(
            d_pb.contains(r#"<w:top w:val="double" w:sz="12" w:space="24" w:color="1B365D"/>"#)
        );
        assert!(d_pb.find("<w:pgMar").unwrap() < d_pb.find("<w:pgBorders").unwrap());
        assert!(d_pb.find("<w:pgBorders").unwrap() < d_pb.find("<w:docGrid").unwrap());

        let pb_clear = set_page_border(
            d_pb,
            &PageBorderSpec {
                style: PageBorderStyle::Single,
                color: "000000".to_string(),
                sz: 4,
                space: 24,
                offset_from: None,
                clear: true,
                section: None,
            },
        )
        .unwrap();
        assert!(!pb_clear.updated_doc_xml.contains("<w:pgBorders"));
    }

    #[test]
    fn crlf_header_footer_paragraphs_strip_carriage_returns_from_wt() {
        let xml = build_header_footer_paragraphs_xml(&SetHeaderFooterSpec {
            text: Some("Top Line\r\nBottom Line\r".to_string()),
            ..Default::default()
        });
        assert!(!xml.contains('\r'));
        assert!(xml.contains("<w:t>Top Line</w:t>"));
        assert!(xml.contains("<w:t>Bottom Line</w:t>"));
    }

    #[test]
    fn watermark_injects_into_first_and_even_headers_and_clears_symmetrically() {
        let doc_title_pg = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:r><w:t>Page 1</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/><w:titlePg/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let settings_even = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:evenAndOddHeaders/></w:settings>"#;

        let mut initial_parts = BTreeMap::new();
        initial_parts.insert("word/settings.xml".to_string(), settings_even.to_string());

        let wm1 = apply_watermark(
            doc_title_pg,
            rels,
            ct,
            &[
                "word/document.xml".to_string(),
                "word/settings.xml".to_string(),
            ],
            &initial_parts,
            &WatermarkSpec {
                text: "CONFIDENTIAL".to_string(),
                color: "C0C0C0".to_string(),
                angle: -45,
                font: "Times New Roman".to_string(),
                size_pt: 0,
                clear: false,
                section: None,
            },
        )
        .unwrap();

        assert_eq!(wm1.sections_updated, vec![0]);
        assert_eq!(
            wm1.created_header_parts,
            vec!["word/header1.xml", "word/header2.xml", "word/header3.xml"]
        );
        assert_eq!(wm1.updated_parts.len(), 3);
        for part in &wm1.created_header_parts {
            let hdr = wm1.updated_parts.get(part).unwrap();
            assert_eq!(hdr.matches("PowerPlusWaterMarkObject1").count(), 1);
            assert!(hdr.contains(r#"string="CONFIDENTIAL""#));
        }
        let doc1 = wm1.updated_doc_xml.as_deref().unwrap();
        assert!(doc1.contains(r#"<w:headerReference w:type="default""#));
        assert!(doc1.contains(r#"<w:headerReference w:type="first""#));
        assert!(doc1.contains(r#"<w:headerReference w:type="even""#));
        assert!(doc1.rfind("<w:headerReference").unwrap() < doc1.find("<w:pgSz").unwrap());

        // Pre-existing first & even header text is preserved across updates, without duplicates,
        // and cleared symmetrically even when settings.xml is omitted from part_contents.
        let mut custom_parts = BTreeMap::new();
        custom_parts.insert(
            "word/header1.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Odd Running Head</w:t></w:r></w:p></w:hdr>"#.to_string(),
        );
        custom_parts.insert(
            "word/header2.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>First Page Header</w:t></w:r></w:p></w:hdr>"#.to_string(),
        );
        custom_parts.insert(
            "word/header3.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Even Running Head</w:t></w:r></w:p></w:hdr>"#.to_string(),
        );
        let rels1 = wm1.updated_rels_xml.as_deref().unwrap();
        let ct1 = wm1.updated_content_types_xml.as_deref().unwrap();
        let part_names1 = vec![
            "word/document.xml".to_string(),
            "word/header1.xml".to_string(),
            "word/header2.xml".to_string(),
            "word/header3.xml".to_string(),
        ];

        let wm2 = apply_watermark(
            doc1,
            rels1,
            ct1,
            &part_names1,
            &custom_parts,
            &WatermarkSpec {
                text: "DRAFT".to_string(),
                color: "808080".to_string(),
                angle: -45,
                font: "Georgia".to_string(),
                size_pt: 48,
                clear: false,
                section: None,
            },
        )
        .unwrap();
        assert!(wm2.created_header_parts.is_empty());
        assert_eq!(wm2.updated_parts.len(), 3);
        assert!(wm2.updated_parts["word/header1.xml"].contains("Odd Running Head"));
        assert!(wm2.updated_parts["word/header2.xml"].contains("First Page Header"));
        assert!(wm2.updated_parts["word/header3.xml"].contains("Even Running Head"));

        // Re-applying watermark updates without duplicating shapes.
        let wm3 = apply_watermark(
            doc1,
            rels1,
            ct1,
            &part_names1,
            &wm2.updated_parts,
            &WatermarkSpec {
                text: "FINAL".to_string(),
                color: "A0A0A0".to_string(),
                angle: 0,
                font: "Times New Roman".to_string(),
                size_pt: 40,
                clear: false,
                section: None,
            },
        )
        .unwrap();
        for p in ["word/header1.xml", "word/header2.xml", "word/header3.xml"] {
            let xml = &wm3.updated_parts[p];
            assert_eq!(xml.matches("PowerPlusWaterMarkObject1").count(), 1, "{p}");
            assert!(xml.contains(r#"string="FINAL""#), "{p}");
            assert!(!xml.contains(r#"string="DRAFT""#), "{p}");
        }

        // Clearing removes watermarks from all three header parts while preserving header text.
        let wm_clear = apply_watermark(
            doc1,
            rels1,
            ct1,
            &part_names1,
            &wm3.updated_parts,
            &WatermarkSpec {
                text: String::new(),
                color: String::new(),
                angle: -45,
                font: String::new(),
                size_pt: 0,
                clear: true,
                section: None,
            },
        )
        .unwrap();
        assert_eq!(wm_clear.updated_parts.len(), 3);
        assert!(!wm_clear.updated_parts["word/header1.xml"].contains("PowerPlusWaterMarkObject"));
        assert!(!wm_clear.updated_parts["word/header2.xml"].contains("PowerPlusWaterMarkObject"));
        assert!(!wm_clear.updated_parts["word/header3.xml"].contains("PowerPlusWaterMarkObject"));
        assert!(wm_clear.updated_parts["word/header1.xml"].contains("Odd Running Head"));
        assert!(wm_clear.updated_parts["word/header2.xml"].contains("First Page Header"));
        assert!(wm_clear.updated_parts["word/header3.xml"].contains("Even Running Head"));
    }

    #[test]
    fn section_continuity_inspector_and_audit_detect_restarts_and_links() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Cover</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Front</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Ch1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Ch2</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgNumType w:start="1"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let infos = inspect_section_continuity(doc).unwrap();
        assert_eq!(infos.len(), 4);
        assert_eq!(infos[0].effective_page_num_format, "decimal");
        assert_eq!(infos[1].effective_page_num_format, "lowerRoman");
        assert_eq!(infos[2].effective_page_num_format, "decimal");
        assert_eq!(infos[3].effective_page_num_format, "decimal");
        assert_eq!(infos[3].orientation, "landscape");
        assert!(infos[3].header_kinds.is_empty());
        assert!(infos[3].footer_kinds.is_empty());

        let issues = audit_section_page_numbering(doc).unwrap();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0].code, "PAG_RESTART_CONTINUITY");
        assert_eq!(issues[0].section_idx, 3);
        assert_eq!(issues[1].code, "PAG_SECTION_LINK");
        assert_eq!(issues[1].section_idx, 3);
    }

    #[test]
    fn section_usable_width_subtracts_gutter_across_multi_section_and_tables() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Sec 0 intro</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>T0</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Sec 1 body</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>T1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="400"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        // Sec 0: 11906 - 1304 - 1304 - 284 = 9014
        assert_eq!(section_usable_width_twips(doc, Some(0)), 9014);
        assert_eq!(section_usable_width_twips_for_table(doc, 0), 9014);
        // Sec 1 (landscape + 400 gutter): 16838 - 1440 - 1440 - 400 = 13558
        assert_eq!(section_usable_width_twips(doc, Some(3)), 13558);
        assert_eq!(section_usable_width_twips(doc, None), 13558);
        assert_eq!(section_usable_width_twips_for_table(doc, 1), 13558);

        // Inserting right after the inline sectPr paragraph (p2.end) lands in Sec 1!
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(
            section_usable_width_twips_at_offset(doc, idx.paragraphs[2].span.end),
            13558
        );
        // Missing sectPr falls back to A4 default (9026).
        let bare = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Plain</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(section_usable_width_twips(bare, Some(0)), 9026);
    }

    #[test]
    fn list_sections_with_settings_and_header_footer_even_odd_toggle() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1000" w:right="1000" w:bottom="1000" w:left="1000" w:gutter="0"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let settings_both = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:mirrorMargins/><w:evenAndOddHeaders/><w:compat/></w:settings>"#;
        let secs = list_sections_with_settings(doc, Some(settings_both)).unwrap();
        assert_eq!(secs.len(), 2);
        assert_eq!(secs[0].margins.gutter, Some(284));
        assert_eq!(secs[1].margins.gutter, Some(0));
        assert_eq!(secs[0].mirror_margins, Some(true));
        assert_eq!(secs[0].even_and_odd_headers, Some(true));
        assert_eq!(secs[1].mirror_margins, Some(true));
        assert_eq!(secs[1].even_and_odd_headers, Some(true));

        let secs_none = list_sections_with_settings(doc, None).unwrap();
        assert_eq!(secs_none[0].mirror_margins, Some(false));
        assert_eq!(secs_none[0].even_and_odd_headers, Some(false));

        // set_header_footer with explicit even_and_odd: Some(true) when settings.xml is None creates minimal settings.xml,
        // and explicit even_and_odd: Some(false) removes <w:evenAndOddHeaders/>.
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let parts = BTreeMap::new();
        let part_names = vec!["word/document.xml".to_string()];

        let enabled = set_header_footer(
            doc,
            rels,
            ct,
            None,
            &part_names,
            &parts,
            0,
            HeaderFooterSlot::Footer,
            HeaderFooterKind::Default,
            &SetHeaderFooterSpec {
                page_num: true,
                even_and_odd: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(enabled.even_and_odd_enabled);
        let created_settings = enabled.updated_settings_xml.unwrap();
        assert!(created_settings.contains("<w:evenAndOddHeaders/>"));

        let disabled = set_header_footer(
            &enabled.updated_doc_xml,
            enabled.updated_rels_xml.as_deref().unwrap_or(rels),
            enabled.updated_content_types_xml.as_deref().unwrap_or(ct),
            Some(&created_settings),
            &part_names,
            &parts,
            0,
            HeaderFooterSlot::Footer,
            HeaderFooterKind::Default,
            &SetHeaderFooterSpec {
                page_num: true,
                even_and_odd: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!disabled.even_and_odd_enabled);
        let cleared_settings = disabled.updated_settings_xml.unwrap();
        assert!(!cleared_settings.contains("evenAndOddHeaders"));
    }
}
