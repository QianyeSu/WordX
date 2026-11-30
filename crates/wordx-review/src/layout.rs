use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, escape_xml_attr};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};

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
struct SectPrSlot {
    span: ByteSpan,
    is_body_trailing: bool,
    para_idx: Option<usize>,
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
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if depth == 0 {
                    open_tag = sect_xml[ev_start..ev_end].to_string();
                } else if depth == 1 {
                    child_start = ev_start;
                    child_name = name;
                    child_attrs = e
                        .attributes()
                        .flatten()
                        .filter_map(|a| {
                            let k = String::from_utf8_lossy(a.key.as_ref()).into_owned();
                            let v = a.unescape_value().ok()?.into_owned();
                            Some((k, v))
                        })
                        .collect();
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if depth == 0 && name == "w:sectPr" {
                    open_tag = sect_xml[ev_start..ev_end]
                        .trim_end_matches("/>")
                        .trim_end()
                        .to_string()
                        + ">";
                    break;
                } else if depth == 1 {
                    let attrs = e
                        .attributes()
                        .flatten()
                        .filter_map(|a| {
                            let k = String::from_utf8_lossy(a.key.as_ref()).into_owned();
                            let v = a.unescape_value().ok()?.into_owned();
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

fn find_body_section_slots(doc_xml: &str) -> Result<Vec<SectPrSlot>, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut slots = Vec::new();
    let mut in_body = false;
    let mut tbl_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut sect_change_depth = 0usize;
    let mut next_para_idx = 0usize;
    let mut cur_top_para_idx: Option<usize> = None;

    let mut sect_depth = 0usize;
    let mut sect_start = 0usize;
    let mut sect_is_trailing = false;
    let mut sect_para_idx = None;
    let mut mc_fallback_depth = 0usize;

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
                if qn.as_ref() == b"mc:Fallback" {
                    mc_fallback_depth += 1;
                    continue;
                }
                if mc_fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:body" => in_body = true,
                    b"w:tbl" if in_body => tbl_depth += 1,
                    b"w:p" if in_body => {
                        if p_depth == 0 {
                            cur_top_para_idx = Some(next_para_idx);
                        }
                        next_para_idx += 1;
                        p_depth += 1;
                    }
                    b"w:pPr" if in_body && p_depth > 0 => ppr_depth += 1,
                    b"w:sectPrChange" => sect_change_depth += 1,
                    b"w:sectPr" if in_body && sect_change_depth == 0 => {
                        if sect_depth == 0 {
                            sect_start = ev_start;
                            sect_is_trailing = p_depth == 0 && tbl_depth == 0;
                            sect_para_idx = if ppr_depth > 0 {
                                cur_top_para_idx
                            } else {
                                None
                            };
                        }
                        sect_depth += 1;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if mc_fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    b"w:p" if in_body => {
                        next_para_idx += 1;
                    }
                    b"w:sectPr" if in_body && sect_change_depth == 0 && sect_depth == 0 => {
                        slots.push(SectPrSlot {
                            span: ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            is_body_trailing: p_depth == 0 && tbl_depth == 0,
                            para_idx: if ppr_depth > 0 {
                                cur_top_para_idx
                            } else {
                                None
                            },
                        });
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    mc_fallback_depth = mc_fallback_depth.saturating_sub(1);
                    continue;
                }
                if mc_fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:sectPr" if in_body && sect_change_depth == 0 && sect_depth > 0 => {
                        sect_depth -= 1;
                        if sect_depth == 0 {
                            slots.push(SectPrSlot {
                                span: ByteSpan {
                                    start: sect_start,
                                    end: ev_end,
                                },
                                is_body_trailing: sect_is_trailing,
                                para_idx: sect_para_idx,
                            });
                        }
                    }
                    b"w:sectPrChange" => sect_change_depth = sect_change_depth.saturating_sub(1),
                    b"w:pPr" if in_body => ppr_depth = ppr_depth.saturating_sub(1),
                    b"w:p" if in_body => {
                        p_depth = p_depth.saturating_sub(1);
                        if p_depth == 0 {
                            cur_top_para_idx = None;
                        }
                    }
                    b"w:tbl" if in_body => tbl_depth = tbl_depth.saturating_sub(1),
                    b"w:body" => in_body = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(slots)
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

    for child in &children {
        match child.name.as_str() {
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

fn find_body_bounds(doc_xml: &str) -> Option<(usize, usize)> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut body_open_end = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) if e.name().as_ref() == b"w:body" => {
                body_open_end = Some(reader.buffer_position() as usize);
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:body" => {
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
        index
            .tables
            .get(t_idx)
            .map(|t| t.span.start)
            .unwrap_or(p_start.span.start)
    } else {
        p_start.span.start
    };
    let end_offset = if let Some(t_idx) = p_end.table_idx {
        index
            .tables
            .get(t_idx)
            .map(|t| t.span.end)
            .unwrap_or(p_end.span.end)
    } else {
        p_end.span.end
    };

    let slots = find_body_section_slots(doc_xml)?;
    let enclosing_slot = slots
        .iter()
        .find(|s| s.span.start >= end_offset)
        .or_else(|| slots.last())
        .cloned();

    let default_sect = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="851" w:footer="992" w:gutter="0"/></w:sectPr>"#;
    let base_sect_xml = enclosing_slot
        .as_ref()
        .map(|s| s.span.slice(doc_xml))
        .unwrap_or(default_sect);

    let portrait_sect = build_oriented_sect_pr(base_sect_xml, false)?;
    let landscape_sect = build_oriented_sect_pr(base_sect_xml, true)?;

    let (body_open_end, body_close_start) = find_body_bounds(doc_xml).ok_or_else(|| {
        ReviewError::Edit("missing <w:body> container in document XML".to_string())
    })?;

    let has_content_before = !doc_xml[body_open_end..start_offset].trim().is_empty();
    let after_end_limit = enclosing_slot
        .as_ref()
        .map(|s| s.span.start)
        .unwrap_or(body_close_start);
    let has_content_after = !doc_xml[end_offset..after_end_limit].trim().is_empty();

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
}
