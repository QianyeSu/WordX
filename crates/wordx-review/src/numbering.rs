use std::collections::{BTreeMap, BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_attr,
    extract_para_style_template, find_body_end_insert_offset, verify_well_formed_xml,
};

use crate::format::TextFormatSpec;
use crate::{ParaSelector, ReviewError, resolve_paragraph};

const NUMBERING_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml";
const NUMBERING_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListKind {
    Bullet,
    Decimal,
    Outline,
}

impl ListKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bullet" | "bullets" | "ul" => Ok(Self::Bullet),
            "decimal" | "numbered" | "ol" | "number" => Ok(Self::Decimal),
            "outline" | "multilevel" | "multi_level" | "multi-level" => Ok(Self::Outline),
            other => Err(ReviewError::Edit(format!(
                "unknown list kind '{other}' (expected bullet|decimal|outline)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListItemInput {
    pub text: String,
    #[serde(default)]
    pub level: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NumberedParaInfo {
    pub para_idx: usize,
    pub num_id: u64,
    pub ilvl: u8,
    pub num_fmt: Option<String>,
    pub abstract_num_id: Option<u64>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddListResult {
    pub num_id: u64,
    pub abstract_num_id: u64,
    pub items_inserted: usize,
    pub first_para_idx: usize,
    pub updated_doc_xml: String,
    pub updated_numbering_xml: String,
    pub updated_content_types_xml: String,
    pub updated_rels_xml: String,
}

/// Optional continuation or restart settings for `add_list_items_with_opts`.
#[derive(Debug, Clone, Default)]
pub struct AddListOptions {
    pub num_id: Option<u64>,
    pub restart: bool,
    pub start: Option<u64>,
}

/// Output returned after rebinding a range of existing numbered paragraphs to a fresh
/// `w:num` carrying `w:startOverride`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartListResult {
    pub new_num_id: u64,
    pub abstract_num_id: u64,
    pub start: u64,
    pub paragraphs_updated: usize,
    pub updated_doc_xml: String,
    pub updated_numbering_xml: String,
}

#[derive(Default)]
pub(crate) struct NumberingLookup {
    pub(crate) num_to_abstract: HashMap<u64, u64>,
    pub(crate) abstract_lvl_fmt: HashMap<(u64, u8), String>,
}

pub(crate) fn parse_numbering_lookup(numbering_xml: &str) -> Result<NumberingLookup, ReviewError> {
    let mut out = NumberingLookup::default();
    let mut reader = Reader::from_str(numbering_xml);
    reader.config_mut().trim_text(false);

    let mut cur_abs_id: Option<u64> = None;
    let mut cur_ilvl: Option<u8> = None;
    let mut cur_num_id: Option<u64> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(format!("invalid numbering.xml: {e}"))),
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:abstractNum" => {
                    cur_abs_id = attr_u64(e, "w:abstractNumId");
                }
                "w:lvl" if cur_abs_id.is_some() => {
                    cur_ilvl = attr_u64(e, "w:ilvl").and_then(|v| u8::try_from(v).ok());
                }
                "w:num" => {
                    cur_num_id = attr_u64(e, "w:numId");
                }
                "w:numFmt" => {
                    if let (Some(abs), Some(ilvl), Some(fmt)) =
                        (cur_abs_id, cur_ilvl, attr_str_val(e, "w:val"))
                    {
                        out.abstract_lvl_fmt.insert((abs, ilvl), fmt);
                    }
                }
                "w:abstractNumId" => {
                    if let (Some(nid), Some(abs)) = (cur_num_id, attr_u64(e, "w:val")) {
                        out.num_to_abstract.insert(nid, abs);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                "w:numFmt" => {
                    if let (Some(abs), Some(ilvl), Some(fmt)) =
                        (cur_abs_id, cur_ilvl, attr_str_val(e, "w:val"))
                    {
                        out.abstract_lvl_fmt.insert((abs, ilvl), fmt);
                    }
                }
                "w:abstractNumId" => {
                    if let (Some(nid), Some(abs)) = (cur_num_id, attr_u64(e, "w:val")) {
                        out.num_to_abstract.insert(nid, abs);
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "w:abstractNum" => {
                    cur_abs_id = None;
                    cur_ilvl = None;
                }
                "w:lvl" => cur_ilvl = None,
                "w:num" => cur_num_id = None,
                _ => {}
            },
            _ => {}
        }
    }

    Ok(out)
}

fn decode_num_attr(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    wordx_span::decode_attr_value(attr)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| attr.value.to_string())
}

fn attr_str_val(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(decode_num_attr(&attr));
        }
    }
    None
}

fn attr_u64(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<u64> {
    attr_str_val(e, key)?.trim().parse::<u64>().ok()
}

/// Lists all paragraphs in `word/document.xml` carrying `<w:numPr>` (`w:numId` > 0 and `w:ilvl`),
/// enriched with `numFmt` and `abstractNumId` when `word/numbering.xml` is provided.
pub fn list_numbered_paragraphs(
    doc_xml: &str,
    numbering_xml: Option<&str>,
) -> Result<Vec<NumberedParaInfo>, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let lookup = match numbering_xml {
        Some(nxml) => parse_numbering_lookup(nxml)?,
        None => NumberingLookup::default(),
    };

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    struct ParaNumScan {
        idx: usize,
        num_id: Option<u64>,
        ilvl: Option<u8>,
        ppr_depth: usize,
        ppr_change_depth: usize,
        in_numpr: bool,
    }

    let mut result = Vec::new();
    let mut fallback_depth = 0usize;
    let mut p_stack: Vec<ParaNumScan> = Vec::new();
    let mut next_para_idx = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        p_stack.push(ParaNumScan {
                            idx,
                            num_id: None,
                            ilvl: None,
                            ppr_depth: 0,
                            ppr_change_depth: 0,
                            in_numpr: false,
                        });
                    }
                    "w:pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.ppr_depth += 1;
                        }
                    }
                    "w:pPrChange" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth > 0
                        {
                            p.ppr_change_depth += 1;
                        }
                    }
                    "w:numPr" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth == 1
                            && p.ppr_change_depth == 0
                        {
                            p.in_numpr = true;
                        }
                    }
                    "w:ilvl" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth == 1
                            && p.ppr_change_depth == 0
                            && p.in_numpr
                        {
                            p.ilvl = attr_u64(e, "w:val").and_then(|v| u8::try_from(v).ok());
                        }
                    }
                    "w:numId" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth == 1
                            && p.ppr_change_depth == 0
                            && p.in_numpr
                        {
                            p.num_id = attr_u64(e, "w:val");
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                match qn.as_ref() {
                    "w:p" => {
                        next_para_idx += 1;
                    }
                    "w:ilvl" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth == 1
                            && p.ppr_change_depth == 0
                            && p.in_numpr
                        {
                            p.ilvl = attr_u64(e, "w:val").and_then(|v| u8::try_from(v).ok());
                        }
                    }
                    "w:numId" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth == 1
                            && p.ppr_change_depth == 0
                            && p.in_numpr
                        {
                            p.num_id = attr_u64(e, "w:val");
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:numPr" => {
                        if let Some(p) = p_stack.last_mut()
                            && p.ppr_depth == 1
                            && p.ppr_change_depth == 0
                        {
                            p.in_numpr = false;
                        }
                    }
                    "w:pPrChange" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.ppr_change_depth = p.ppr_change_depth.saturating_sub(1);
                        }
                    }
                    "w:pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.ppr_depth = p.ppr_depth.saturating_sub(1);
                            if p.ppr_depth == 0 {
                                p.in_numpr = false;
                                p.ppr_change_depth = 0;
                            }
                        }
                    }
                    "w:p" => {
                        if let Some(p) = p_stack.pop() {
                            if let Some(num_id) = p.num_id.filter(|&id| id > 0) {
                                let ilvl = p.ilvl.unwrap_or(0);
                                let abs_id = lookup.num_to_abstract.get(&num_id).copied();
                                let num_fmt = abs_id.and_then(|aid| {
                                    lookup.abstract_lvl_fmt.get(&(aid, ilvl)).cloned()
                                });
                                let text = index
                                    .paragraphs
                                    .get(p.idx)
                                    .map(|para| para.final_text.clone())
                                    .unwrap_or_default();
                                result.push(NumberedParaInfo {
                                    para_idx: p.idx,
                                    num_id,
                                    ilvl,
                                    num_fmt,
                                    abstract_num_id: abs_id,
                                    text,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    result.sort_by_key(|item| item.para_idx);
    Ok(result)
}

/// Ensures `[Content_Types].xml` registers `/word/numbering.xml` via `PatchSet`.
pub fn ensure_numbering_in_content_types(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    let mut depth = 0usize;
    let mut root_qname = String::from("Types");
    let mut close_offset = None;
    let mut empty_root_span: Option<ByteSpan> = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) => {
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_qname = e.name().as_ref().to_string();
                } else if e.local_name().as_ref() == "Override"
                    && attr_str_val(e, "PartName")
                        .is_some_and(|p| p.eq_ignore_ascii_case("/word/numbering.xml"))
                {
                    return Ok((ct_xml.to_string(), false));
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_qname = e.name().as_ref().to_string();
                    empty_root_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if e.local_name().as_ref() == "Override"
                    && attr_str_val(e, "PartName")
                        .is_some_and(|p| p.eq_ignore_ascii_case("/word/numbering.xml"))
                {
                    return Ok((ct_xml.to_string(), false));
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    close_offset = Some(ev_start);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    let child_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let override_tag = format!(
        r#"<{child_prefix}Override PartName="/word/numbering.xml" ContentType="{NUMBERING_CONTENT_TYPE}"/>"#
    );
    let mut patches = PatchSet::new();
    if let Some(empty_sp) = empty_root_span {
        let open = empty_sp.slice(ct_xml).trim_end_matches("/>").trim_end();
        patches.replace(empty_sp, format!("{open}>{override_tag}</{root_qname}>"));
    } else if let Some(insert_at) = close_offset {
        patches.insert_at(insert_at, override_tag);
    } else {
        return Err(ReviewError::Xml(
            "missing </Types> in [Content_Types].xml".into(),
        ));
    }
    let updated = patches.apply(ct_xml)?;
    Ok((updated, true))
}

/// Ensures `word/_rels/document.xml.rels` links `numbering.xml` via `PatchSet`.
pub fn ensure_numbering_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    let mut max_id = 0usize;
    let mut depth = 0usize;
    let mut root_qname = String::from("Relationships");
    let mut close_offset = None;
    let mut empty_root_span: Option<ByteSpan> = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                if depth == 0 && e.local_name().as_ref() == "Relationships" {
                    root_qname = e.name().as_ref().to_string();
                    if is_empty {
                        empty_root_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if e.local_name().as_ref() == "Relationship" {
                    let mut is_numbering = false;
                    for attr in e.attributes().flatten() {
                        let v = decode_num_attr(&attr);
                        match attr.key.as_ref() {
                            "Id" => {
                                if let Some(n) = v.strip_prefix("rId").and_then(|s| s.parse().ok())
                                {
                                    max_id = max_id.max(n);
                                }
                            }
                            "Type" if v == NUMBERING_REL_TYPE => is_numbering = true,
                            "Target"
                                if v.trim_start_matches('/') == "word/numbering.xml"
                                    || v == "numbering.xml" =>
                            {
                                is_numbering = true;
                            }
                            _ => {}
                        }
                    }
                    if is_numbering {
                        return Ok((rels_xml.to_string(), false));
                    }
                }
                if !is_empty {
                    depth += 1;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.local_name().as_ref() == "Relationships" {
                    close_offset = Some(ev_start);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    let child_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let rid = format!("rId{}", max_id + 1);
    let rel_tag = format!(
        r#"<{child_prefix}Relationship Id="{}" Type="{NUMBERING_REL_TYPE}" Target="numbering.xml"/>"#,
        escape_xml_attr(&rid)
    );
    let mut patches = PatchSet::new();
    if let Some(empty_sp) = empty_root_span {
        let open = empty_sp.slice(rels_xml).trim_end_matches("/>").trim_end();
        patches.replace(empty_sp, format!("{open}>{rel_tag}</{root_qname}>"));
    } else if let Some(insert_at) = close_offset {
        patches.insert_at(insert_at, rel_tag);
    } else {
        return Err(ReviewError::Xml(
            "missing </Relationships> in document.xml.rels".into(),
        ));
    }
    let updated = patches.apply(rels_xml)?;
    Ok((updated, true))
}

fn build_abstract_num_xml(abs_id: u64, kind: ListKind) -> String {
    let mut lvls = String::new();
    for lvl in 0..9u8 {
        let left = 720u32 * u32::from(lvl + 1);
        let (fmt, lvl_text) = match kind {
            ListKind::Bullet => {
                let glyph = match lvl % 3 {
                    0 => "•",
                    1 => "◦",
                    _ => "▪",
                };
                ("bullet", glyph.to_string())
            }
            ListKind::Decimal => match lvl % 3 {
                0 => ("decimal", format!("%{}.", lvl + 1)),
                1 => ("lowerLetter", format!("%{}.", lvl + 1)),
                _ => ("lowerRoman", format!("%{}.", lvl + 1)),
            },
            ListKind::Outline => {
                let mut pattern = String::new();
                for j in 1..=(lvl + 1) {
                    if j > 1 {
                        pattern.push('.');
                    }
                    pattern.push('%');
                    pattern.push_str(&j.to_string());
                }
                if lvl == 0 {
                    pattern.push('.');
                }
                ("decimal", pattern)
            }
        };
        lvls.push_str(&format!(
            r#"<w:lvl w:ilvl="{lvl}"><w:start w:val="1"/><w:numFmt w:val="{fmt}"/><w:lvlText w:val="{}"/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="{left}" w:hanging="360"/></w:pPr></w:lvl>"#,
            escape_xml_attr(&lvl_text)
        ));
    }

    format!(
        r#"<w:abstractNum w:abstractNumId="{abs_id}"><w:multiLevelType w:val="multilevel"/>{lvls}</w:abstractNum>"#
    )
}

pub(crate) fn upsert_numbering_definition(
    existing_numbering_xml: Option<&str>,
    kind: ListKind,
    start_override: Option<u64>,
) -> Result<(String, u64, u64), ReviewError> {
    let override_xml = start_override
        .map(|s| {
            format!(r#"<w:lvlOverride w:ilvl="0"><w:startOverride w:val="{s}"/></w:lvlOverride>"#)
        })
        .unwrap_or_default();

    let Some(xml) = existing_numbering_xml else {
        let abs_id = 0u64;
        let num_id = 1u64;
        let abs_xml = build_abstract_num_xml(abs_id, kind);
        let num_xml = format!(
            r#"<w:num w:numId="{num_id}"><w:abstractNumId w:val="{abs_id}"/>{override_xml}</w:num>"#
        );
        let full = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{abs_xml}{num_xml}</w:numbering>"#
        );
        return Ok((full, abs_id, num_id));
    };

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut max_abs_id: Option<u64> = None;
    let mut max_num_id: u64 = 0;
    let mut first_num_start: Option<usize> = None;
    let mut mac_cleanup_start: Option<usize> = None;
    let mut close_offset: Option<usize> = None;
    let mut empty_root: Option<(ByteSpan, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid numbering.xml: {e}")))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                "w:abstractNum" => {
                    if let Some(id) = attr_u64(e, "w:abstractNumId") {
                        max_abs_id = Some(max_abs_id.map_or(id, |m| m.max(id)));
                    }
                }
                "w:num" => {
                    if first_num_start.is_none() {
                        first_num_start = Some(ev_start);
                    }
                    if let Some(id) = attr_u64(e, "w:numId") {
                        max_num_id = max_num_id.max(id);
                    }
                }
                "w:numIdMacAtCleanup" => {
                    if mac_cleanup_start.is_none() {
                        mac_cleanup_start = Some(ev_start);
                    }
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                "w:numbering" => {
                    let tag = &xml[ev_start..ev_end];
                    let prefix = tag.strip_suffix("/>").unwrap_or(tag).trim_end();
                    empty_root = Some((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        prefix.to_string(),
                    ));
                }
                "w:abstractNum" => {
                    if let Some(id) = attr_u64(e, "w:abstractNumId") {
                        max_abs_id = Some(max_abs_id.map_or(id, |m| m.max(id)));
                    }
                }
                "w:num" => {
                    if first_num_start.is_none() {
                        first_num_start = Some(ev_start);
                    }
                    if let Some(id) = attr_u64(e, "w:numId") {
                        max_num_id = max_num_id.max(id);
                    }
                }
                "w:numIdMacAtCleanup" => {
                    if mac_cleanup_start.is_none() {
                        mac_cleanup_start = Some(ev_start);
                    }
                }
                _ => {}
            },
            Event::End(ref e) if e.name().as_ref() == "w:numbering" => {
                close_offset = Some(ev_start);
            }
            _ => {}
        }
    }

    let abs_id = max_abs_id.map_or(0, |m| m + 1);
    let num_id = max_num_id + 1;
    let abs_xml = build_abstract_num_xml(abs_id, kind);
    let num_xml = format!(
        r#"<w:num w:numId="{num_id}"><w:abstractNumId w:val="{abs_id}"/>{override_xml}</w:num>"#
    );

    let mut patches = PatchSet::new();
    if let Some((span, open_prefix)) = empty_root {
        patches.replace(
            span,
            format!("{open_prefix}>{abs_xml}{num_xml}</w:numbering>"),
        );
    } else {
        let close_pos = close_offset.ok_or_else(|| {
            ReviewError::Xml("missing </w:numbering> in word/numbering.xml".into())
        })?;
        let tail_pos = mac_cleanup_start.unwrap_or(close_pos);
        if let Some(num_pos) = first_num_start {
            // Preserve CT_Numbering schema order: all <w:abstractNum> precede all <w:num>,
            // and all <w:num> precede <w:numIdMacAtCleanup/>.
            patches.insert_at(num_pos, abs_xml);
            patches.insert_at(tail_pos, num_xml);
        } else {
            patches.insert_at(tail_pos, format!("{abs_xml}{num_xml}"));
        }
    }

    let updated = patches.apply(xml)?;
    Ok((updated, abs_id, num_id))
}

fn append_num_override_in_numbering(
    numbering_xml: &str,
    abs_id: u64,
    start: u64,
) -> Result<(String, u64), ReviewError> {
    let mut reader = Reader::from_str(numbering_xml);
    reader.config_mut().trim_text(false);

    let mut max_num_id: u64 = 0;
    let mut mac_cleanup_start: Option<usize> = None;
    let mut close_offset: Option<usize> = None;
    let mut empty_root: Option<(ByteSpan, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid numbering.xml: {e}")))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                "w:num" => {
                    if let Some(id) = attr_u64(e, "w:numId") {
                        max_num_id = max_num_id.max(id);
                    }
                }
                "w:numIdMacAtCleanup" => {
                    if mac_cleanup_start.is_none() {
                        mac_cleanup_start = Some(ev_start);
                    }
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                "w:numbering" => {
                    let tag = &numbering_xml[ev_start..ev_end];
                    let prefix = tag.strip_suffix("/>").unwrap_or(tag).trim_end();
                    empty_root = Some((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        prefix.to_string(),
                    ));
                }
                "w:num" => {
                    if let Some(id) = attr_u64(e, "w:numId") {
                        max_num_id = max_num_id.max(id);
                    }
                }
                "w:numIdMacAtCleanup" => {
                    if mac_cleanup_start.is_none() {
                        mac_cleanup_start = Some(ev_start);
                    }
                }
                _ => {}
            },
            Event::End(ref e) if e.name().as_ref() == "w:numbering" => {
                close_offset = Some(ev_start);
            }
            _ => {}
        }
    }

    let new_num_id = max_num_id + 1;
    let num_xml = format!(
        r#"<w:num w:numId="{new_num_id}"><w:abstractNumId w:val="{abs_id}"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="{start}"/></w:lvlOverride></w:num>"#
    );

    let mut patches = PatchSet::new();
    if let Some((span, open_prefix)) = empty_root {
        patches.replace(span, format!("{open_prefix}>{num_xml}</w:numbering>"));
    } else {
        let close_pos = close_offset.ok_or_else(|| {
            ReviewError::Xml("missing </w:numbering> in word/numbering.xml".into())
        })?;
        patches.insert_at(mac_cleanup_start.unwrap_or(close_pos), num_xml);
    }

    let updated = patches.apply(numbering_xml)?;
    Ok((updated, new_num_id))
}

fn find_para_num_id(para_xml: &str) -> Option<u64> {
    let mut reader = Reader::from_str(para_xml);
    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut in_numpr = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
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
                    "w:pPr" if p_depth == 1 => ppr_depth += 1,
                    "w:pPrChange" if p_depth == 1 && ppr_depth > 0 => ppr_change_depth += 1,
                    "w:numPr" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        in_numpr = true;
                    }
                    "w:numId"
                        if in_numpr && p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 =>
                    {
                        return attr_u64(e, "w:val").filter(|&v| v > 0);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && in_numpr
                    && p_depth == 1
                    && ppr_depth == 1
                    && ppr_change_depth == 0
                    && e.name().as_ref() == "w:numId" =>
            {
                return attr_u64(e, "w:val").filter(|&v| v > 0);
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:numPr" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        in_numpr = false;
                    }
                    "w:pPrChange" if p_depth == 1 && ppr_change_depth > 0 => {
                        ppr_change_depth -= 1;
                    }
                    "w:pPr" if p_depth == 1 && ppr_depth > 0 => {
                        ppr_depth -= 1;
                        if ppr_depth == 0 {
                            in_numpr = false;
                            ppr_change_depth = 0;
                        }
                    }
                    "w:p" => p_depth = p_depth.saturating_sub(1),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

/// Inserts multi-level native Word list items (`<w:numPr>`) into `word/document.xml` via `PatchSet`,
/// creating or extending `word/numbering.xml` and registering it in `[Content_Types].xml` and
/// `word/_rels/document.xml.rels`.
pub fn add_list_items(
    doc_xml: &str,
    numbering_xml: Option<&str>,
    content_types_xml: &str,
    rels_xml: &str,
    after_para: Option<&ParaSelector>,
    items: &[ListItemInput],
    kind: ListKind,
) -> Result<AddListResult, ReviewError> {
    add_list_items_with_opts(
        doc_xml,
        numbering_xml,
        content_types_xml,
        rels_xml,
        after_para,
        items,
        kind,
        &AddListOptions::default(),
    )
}

/// Inserts native Word list items with continuation (`num_id`) or restart (`restart` / `start`)
/// `w:startOverride` support.
#[allow(clippy::too_many_arguments)]
pub fn add_list_items_with_opts(
    doc_xml: &str,
    numbering_xml: Option<&str>,
    content_types_xml: &str,
    rels_xml: &str,
    after_para: Option<&ParaSelector>,
    items: &[ListItemInput],
    kind: ListKind,
    list_opts: &AddListOptions,
) -> Result<AddListResult, ReviewError> {
    if items.is_empty() {
        return Err(ReviewError::Edit("list items must not be empty".into()));
    }
    for item in items {
        if item.level > 8 {
            return Err(ReviewError::Edit(format!(
                "list level {} out of OOXML range 0..=8",
                item.level
            )));
        }
    }

    let index = DocumentIndex::parse(doc_xml)?;
    let (insert_offset, first_para_idx, run_style, after_num_id) = if let Some(sel) = after_para {
        let p = resolve_paragraph(&index, sel)?;
        let p_xml = p.span.slice(doc_xml);
        let tpl = extract_para_style_template(p_xml);
        (
            p.span.end,
            p.index + 1,
            tpl.run_style,
            find_para_num_id(p_xml),
        )
    } else {
        let off = find_body_end_insert_offset(doc_xml)?
            .ok_or_else(|| ReviewError::Xml("missing <w:sectPr>/<w:body>".into()))?;
        (off, index.paragraphs.len(), RunStyle::default(), None)
    };

    let start_override = if list_opts.restart {
        Some(list_opts.start.unwrap_or(1))
    } else {
        list_opts.start
    };

    let (updated_numbering_xml, abstract_num_id, num_id) = if let Some(target_num_id) =
        list_opts.num_id
    {
        let nxml = numbering_xml.ok_or_else(|| {
            ReviewError::Edit(format!(
                "cannot reference numId={target_num_id}: document has no word/numbering.xml"
            ))
        })?;
        let lookup = parse_numbering_lookup(nxml)?;
        let abs_id = *lookup.num_to_abstract.get(&target_num_id).ok_or_else(|| {
            ReviewError::Edit(format!(
                "numId={target_num_id} not found in word/numbering.xml"
            ))
        })?;
        if let Some(start_val) = start_override {
            let (updated_nxml, new_num_id) =
                append_num_override_in_numbering(nxml, abs_id, start_val)?;
            (updated_nxml, abs_id, new_num_id)
        } else {
            (nxml.to_string(), abs_id, target_num_id)
        }
    } else if list_opts.restart {
        if let (Some(nxml), Some(anchor_nid)) = (numbering_xml, after_num_id) {
            let lookup = parse_numbering_lookup(nxml)?;
            if let Some(&abs_id) = lookup.num_to_abstract.get(&anchor_nid) {
                let (updated_nxml, new_num_id) =
                    append_num_override_in_numbering(nxml, abs_id, start_override.unwrap_or(1))?;
                (updated_nxml, abs_id, new_num_id)
            } else {
                upsert_numbering_definition(numbering_xml, kind, start_override)?
            }
        } else {
            upsert_numbering_definition(numbering_xml, kind, start_override)?
        }
    } else {
        upsert_numbering_definition(numbering_xml, kind, start_override)?
    };

    let (updated_content_types_xml, _) = ensure_numbering_in_content_types(content_types_xml)?;
    let (updated_rels_xml, _) = ensure_numbering_in_rels(rels_xml)?;

    let mut paras_xml = String::new();
    for item in items {
        let run_xml = RunBuilder::from_style(&item.text, &run_style).build_xml();
        paras_xml.push_str(&format!(
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{}"/><w:numId w:val="{num_id}"/></w:numPr></w:pPr>{run_xml}</w:p>"#,
            item.level
        ));
    }

    let mut patches = PatchSet::new();
    patches.insert_at(insert_offset, paras_xml);
    let updated_doc_xml = patches.apply(doc_xml)?;

    Ok(AddListResult {
        num_id,
        abstract_num_id,
        items_inserted: items.len(),
        first_para_idx,
        updated_doc_xml,
        updated_numbering_xml,
        updated_content_types_xml,
        updated_rels_xml,
    })
}

/// Rebinds an existing sequence of numbered paragraphs (`start_para..=end_para_inclusive`) in
/// `word/document.xml` onto a fresh `<w:num>` pointing to their original `abstractNumId` with
/// `<w:lvlOverride w:ilvl="0"><w:startOverride w:val="{start}"/></w:lvlOverride>`.
pub fn restart_list_range(
    doc_xml: &str,
    numbering_xml: &str,
    start_para: usize,
    end_para_inclusive: usize,
    start: u64,
) -> Result<RestartListResult, ReviewError> {
    if start_para > end_para_inclusive {
        return Err(ReviewError::Edit(format!(
            "invalid range p{start_para}..p{end_para_inclusive}"
        )));
    }
    let index = DocumentIndex::parse(doc_xml)?;
    if end_para_inclusive >= index.paragraphs.len() {
        return Err(ReviewError::Edit(format!(
            "range end p{end_para_inclusive} out of bounds (total paragraphs: {})",
            index.paragraphs.len()
        )));
    }

    let lookup = parse_numbering_lookup(numbering_xml)?;

    struct RestartParaFrame {
        idx: usize,
        ppr_depth: usize,
        ppr_change_depth: usize,
        in_numpr: bool,
    }

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<RestartParaFrame> = Vec::new();
    let mut num_id_open_start: Option<usize> = None;
    let mut pending_open_val: Option<u64> = None;
    let mut found_targets: Vec<(ByteSpan, u64)> = Vec::new();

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
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(RestartParaFrame {
                            idx,
                            ppr_depth: 0,
                            ppr_change_depth: 0,
                            in_numpr: false,
                        });
                    }
                    "w:pPr" => {
                        if let Some(top) = para_stack.last_mut() {
                            top.ppr_depth += 1;
                        }
                    }
                    "w:pPrChange" => {
                        if let Some(top) = para_stack.last_mut()
                            && top.ppr_depth > 0
                        {
                            top.ppr_change_depth += 1;
                        }
                    }
                    "w:numPr" => {
                        if let Some(top) = para_stack.last_mut()
                            && top.ppr_depth == 1
                            && top.ppr_change_depth == 0
                        {
                            top.in_numpr = true;
                        }
                    }
                    "w:numId" => {
                        if let Some(top) = para_stack.last()
                            && top.ppr_depth == 1
                            && top.ppr_change_depth == 0
                            && top.in_numpr
                            && top.idx >= start_para
                            && top.idx <= end_para_inclusive
                            && let Some(val) = attr_u64(e, "w:val").filter(|&v| v > 0)
                        {
                            num_id_open_start = Some(ev_start);
                            pending_open_val = Some(val);
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:numId" => {
                        if let Some(top) = para_stack.last()
                            && top.ppr_depth == 1
                            && top.ppr_change_depth == 0
                            && top.in_numpr
                            && top.idx >= start_para
                            && top.idx <= end_para_inclusive
                            && let Some(val) = attr_u64(e, "w:val").filter(|&v| v > 0)
                        {
                            found_targets.push((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                val,
                            ));
                        }
                    }
                    _ => {}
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
                    "w:numId" => {
                        if let (Some(st), Some(val)) =
                            (num_id_open_start.take(), pending_open_val.take())
                        {
                            found_targets.push((
                                ByteSpan {
                                    start: st,
                                    end: ev_end,
                                },
                                val,
                            ));
                        }
                    }
                    "w:numPr" => {
                        if let Some(top) = para_stack.last_mut()
                            && top.ppr_depth == 1
                            && top.ppr_change_depth == 0
                        {
                            top.in_numpr = false;
                        }
                    }
                    "w:pPrChange" => {
                        if let Some(top) = para_stack.last_mut() {
                            top.ppr_change_depth = top.ppr_change_depth.saturating_sub(1);
                        }
                    }
                    "w:pPr" => {
                        if let Some(top) = para_stack.last_mut() {
                            top.ppr_depth = top.ppr_depth.saturating_sub(1);
                            if top.ppr_depth == 0 {
                                top.in_numpr = false;
                                top.ppr_change_depth = 0;
                            }
                        }
                    }
                    "w:p" => {
                        para_stack.pop();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if found_targets.is_empty() {
        return Err(ReviewError::Edit(format!(
            "no numbered paragraphs found in range p{start_para}..p{end_para_inclusive}"
        )));
    }

    let mut target_abs_id: Option<u64> = None;
    for &(_, old_num_id) in &found_targets {
        let abs = *lookup.num_to_abstract.get(&old_num_id).ok_or_else(|| {
            ReviewError::Edit(format!(
                "numId={old_num_id} referenced in range p{start_para}..p{end_para_inclusive} not found in word/numbering.xml"
            ))
        })?;
        match target_abs_id {
            None => target_abs_id = Some(abs),
            Some(prev) if prev == abs => {}
            Some(prev) => {
                return Err(ReviewError::Edit(format!(
                    "range p{start_para}..p{end_para_inclusive} mixes distinct abstractNumId definitions ({prev} and {abs})"
                )));
            }
        }
    }
    let Some(abs_id) = target_abs_id else {
        return Err(ReviewError::Edit(format!(
            "range p{start_para}..p{end_para_inclusive} has no list paragraphs"
        )));
    };

    let (updated_numbering_xml, new_num_id) =
        append_num_override_in_numbering(numbering_xml, abs_id, start)?;

    let mut patches = PatchSet::new();
    let replacement = format!(r#"<w:numId w:val="{new_num_id}"/>"#);
    for &(span, _) in &found_targets {
        patches.replace(span, replacement.clone());
    }
    let updated_doc_xml = patches.apply(doc_xml)?;

    Ok(RestartListResult {
        new_num_id,
        abstract_num_id: abs_id,
        start,
        paragraphs_updated: found_targets.len(),
        updated_doc_xml,
        updated_numbering_xml,
    })
}

/// Summary returned by [`sync_heading_numbering_fonts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberingSyncReport {
    pub abstract_num_ids_updated: Vec<u64>,
    pub levels_updated: usize,
}

/// Parsed `<w:lvl>` typography and metadata in `word/numbering.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NumberingLvlInfo {
    pub ilvl: u8,
    pub num_fmt: Option<String>,
    pub lvl_text: Option<String>,
    pub p_style: Option<String>,
    pub start: Option<u64>,
    pub font_ascii: Option<String>,
    pub font_east_asia: Option<String>,
    pub size_half_pt: Option<u32>,
    pub color: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
}

/// Rich inspection map over `word/numbering.xml` used for numbering sync and linting.
#[derive(Debug, Clone, Default)]
pub struct NumberingInspectionMap {
    pub num_to_abstract: HashMap<u64, u64>,
    pub num_start_overrides: HashMap<(u64, u8), u64>,
    pub abstract_levels: HashMap<(u64, u8), NumberingLvlInfo>,
    pub style_to_lvl: BTreeMap<String, (u64, u8)>,
}

fn read_attr_unescaped(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                return Some(v.into_owned());
            }
        }
    }
    None
}

fn read_attr_u64_unescaped(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<u64> {
    read_attr_unescaped(e, key)?.trim().parse::<u64>().ok()
}

fn parse_on_off_attr(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match read_attr_unescaped(e, "w:val") {
        None => true,
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ),
    }
}

/// Inspects `word/numbering.xml`, extracting `w:num -> w:abstractNumId`, `<w:lvlOverride>`,
/// `<w:lvl><w:pStyle>`, and `<w:lvl><w:rPr>` typography.
pub fn inspect_numbering_map(numbering_xml: &str) -> Result<NumberingInspectionMap, ReviewError> {
    let mut out = NumberingInspectionMap::default();
    let mut reader = Reader::from_str(numbering_xml);
    reader.config_mut().trim_text(false);

    let mut cur_abs_id: Option<u64> = None;
    let mut cur_num_id: Option<u64> = None;
    let mut cur_override_ilvl: Option<u8> = None;
    let mut cur_lvl: Option<NumberingLvlInfo> = None;
    let mut lvl_depth = 0usize;
    let mut in_lvl_rpr = false;

    let record_rpr =
        |qn: &str, e: &quick_xml::events::BytesStart<'_>, lvl: &mut NumberingLvlInfo| match qn {
            "w:rFonts" => {
                if let Some(f) =
                    read_attr_unescaped(e, "w:ascii").or_else(|| read_attr_unescaped(e, "w:hAnsi"))
                {
                    let t = f.trim();
                    if !t.is_empty() {
                        lvl.font_ascii = Some(t.to_string());
                    }
                }
                if let Some(ea) = read_attr_unescaped(e, "w:eastAsia") {
                    let t = ea.trim();
                    if !t.is_empty() {
                        lvl.font_east_asia = Some(t.to_string());
                    }
                }
            }
            "w:sz" => {
                if let Some(hp) =
                    read_attr_unescaped(e, "w:val").and_then(|v| v.trim().parse::<u32>().ok())
                {
                    lvl.size_half_pt = Some(hp);
                }
            }
            "w:color" => {
                if let Some(c) = read_attr_unescaped(e, "w:val") {
                    let t = c.trim();
                    if !t.is_empty() && !t.eq_ignore_ascii_case("auto") {
                        lvl.color = Some(t.trim_start_matches('#').to_ascii_uppercase());
                    }
                }
            }
            "w:b" => lvl.bold = Some(parse_on_off_attr(e)),
            "w:i" => lvl.italic = Some(parse_on_off_attr(e)),
            _ => {}
        };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(format!("invalid numbering.xml: {e}"))),
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if let Some(ref mut lvl) = cur_lvl {
                    lvl_depth += 1;
                    if lvl_depth == 2 && qn.as_ref() == "w:rPr" {
                        in_lvl_rpr = true;
                    } else if in_lvl_rpr && lvl_depth == 3 {
                        record_rpr(qn.as_ref(), e, lvl);
                    } else if lvl_depth == 2 {
                        match qn.as_ref() {
                            "w:numFmt" => lvl.num_fmt = read_attr_unescaped(e, "w:val"),
                            "w:lvlText" => lvl.lvl_text = read_attr_unescaped(e, "w:val"),
                            "w:pStyle" => lvl.p_style = read_attr_unescaped(e, "w:val"),
                            "w:start" => lvl.start = read_attr_u64_unescaped(e, "w:val"),
                            _ => {}
                        }
                    }
                    continue;
                }

                match qn.as_ref() {
                    "w:abstractNum" => {
                        cur_abs_id = read_attr_u64_unescaped(e, "w:abstractNumId");
                    }
                    "w:lvl" if cur_abs_id.is_some() => {
                        if let Some(ilvl) =
                            read_attr_u64_unescaped(e, "w:ilvl").and_then(|v| u8::try_from(v).ok())
                        {
                            cur_lvl = Some(NumberingLvlInfo {
                                ilvl,
                                ..Default::default()
                            });
                            lvl_depth = 1;
                            in_lvl_rpr = false;
                        }
                    }
                    "w:num" => {
                        cur_num_id = read_attr_u64_unescaped(e, "w:numId");
                    }
                    "w:lvlOverride" if cur_num_id.is_some() => {
                        cur_override_ilvl =
                            read_attr_u64_unescaped(e, "w:ilvl").and_then(|v| u8::try_from(v).ok());
                    }
                    "w:abstractNumId" => {
                        if let (Some(nid), Some(abs)) =
                            (cur_num_id, read_attr_u64_unescaped(e, "w:val"))
                        {
                            out.num_to_abstract.insert(nid, abs);
                        }
                    }
                    "w:startOverride" => {
                        if let (Some(nid), Some(ilvl), Some(s)) = (
                            cur_num_id,
                            cur_override_ilvl,
                            read_attr_u64_unescaped(e, "w:val"),
                        ) {
                            out.num_start_overrides.insert((nid, ilvl), s);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                if let Some(ref mut lvl) = cur_lvl {
                    if in_lvl_rpr && lvl_depth == 2 {
                        record_rpr(qn.as_ref(), e, lvl);
                    } else if lvl_depth == 1 {
                        match qn.as_ref() {
                            "w:numFmt" => lvl.num_fmt = read_attr_unescaped(e, "w:val"),
                            "w:lvlText" => lvl.lvl_text = read_attr_unescaped(e, "w:val"),
                            "w:pStyle" => lvl.p_style = read_attr_unescaped(e, "w:val"),
                            "w:start" => lvl.start = read_attr_u64_unescaped(e, "w:val"),
                            _ => {}
                        }
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:abstractNumId" => {
                        if let (Some(nid), Some(abs)) =
                            (cur_num_id, read_attr_u64_unescaped(e, "w:val"))
                        {
                            out.num_to_abstract.insert(nid, abs);
                        }
                    }
                    "w:startOverride" => {
                        if let (Some(nid), Some(ilvl), Some(s)) = (
                            cur_num_id,
                            cur_override_ilvl,
                            read_attr_u64_unescaped(e, "w:val"),
                        ) {
                            out.num_start_overrides.insert((nid, ilvl), s);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if let Some(lvl) = cur_lvl.take() {
                    if lvl_depth == 2 && qn.as_ref() == "w:rPr" {
                        in_lvl_rpr = false;
                    }
                    lvl_depth = lvl_depth.saturating_sub(1);
                    if lvl_depth == 0 {
                        if let Some(abs) = cur_abs_id {
                            if let Some(ref ps) = lvl.p_style {
                                out.style_to_lvl
                                    .entry(ps.clone())
                                    .or_insert((abs, lvl.ilvl));
                            }
                            out.abstract_levels.insert((abs, lvl.ilvl), lvl);
                        }
                    } else {
                        cur_lvl = Some(lvl);
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:abstractNum" => cur_abs_id = None,
                    "w:lvlOverride" => cur_override_ilvl = None,
                    "w:num" => cur_num_id = None,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

fn extract_inline_para_num_pr(para_xml: &str) -> (Option<u64>, Option<u8>, Option<u8>) {
    let mut num_id: Option<u64> = None;
    let mut ilvl: Option<u8> = None;
    let mut outline_lvl: Option<u8> = None;
    if !para_xml.contains("<w:pPr") {
        return (None, None, None);
    }
    let mut reader = Reader::from_str(para_xml);
    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut in_num_pr = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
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
                    "w:pPr" if p_depth == 1 => ppr_depth += 1,
                    "w:pPrChange" if p_depth == 1 && ppr_depth > 0 => ppr_change_depth += 1,
                    "w:numPr" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        in_num_pr = true;
                    }
                    "w:numId"
                        if in_num_pr && p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 =>
                    {
                        num_id = read_attr_u64_unescaped(e, "w:val");
                    }
                    "w:ilvl"
                        if in_num_pr && p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 =>
                    {
                        ilvl =
                            read_attr_u64_unescaped(e, "w:val").and_then(|v| u8::try_from(v).ok());
                    }
                    "w:outlineLvl" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        outline_lvl =
                            read_attr_u64_unescaped(e, "w:val").and_then(|v| u8::try_from(v).ok());
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 1
                    && ppr_change_depth == 0 =>
            {
                match e.name().as_ref() {
                    "w:numId" if in_num_pr => num_id = read_attr_u64_unescaped(e, "w:val"),
                    "w:ilvl" if in_num_pr => {
                        ilvl =
                            read_attr_u64_unescaped(e, "w:val").and_then(|v| u8::try_from(v).ok());
                    }
                    "w:outlineLvl" => {
                        outline_lvl =
                            read_attr_u64_unescaped(e, "w:val").and_then(|v| u8::try_from(v).ok());
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:numPr" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        in_num_pr = false;
                    }
                    "w:pPrChange" if p_depth == 1 && ppr_change_depth > 0 => {
                        ppr_change_depth -= 1;
                    }
                    "w:pPr" if p_depth == 1 && ppr_depth > 0 => {
                        ppr_depth -= 1;
                        if ppr_depth == 0 {
                            break;
                        }
                    }
                    "w:p" => p_depth = p_depth.saturating_sub(1),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    (num_id, ilvl, outline_lvl)
}

/// Synchronizes `<w:lvl><w:rPr>` typography in `word/numbering.xml` to match `spec` for
/// heading paragraphs in `target_paras` and/or a targeted `target_style_id` (resolving
/// inline `<w:numPr>`, style `<w:numPr>`, and `<w:lvl><w:pStyle>` bindings in strict `CT_Lvl`
/// and `CT_RPr` schema order via `PatchSet`).
pub fn sync_heading_numbering_fonts(
    doc_xml: &str,
    numbering_xml: &str,
    styles_xml: Option<&str>,
    target_paras: &[usize],
    target_style_id: Option<&str>,
    spec: &TextFormatSpec,
) -> Result<(String, NumberingSyncReport), ReviewError> {
    let nmap = inspect_numbering_map(numbering_xml)?;
    let styles_cat = styles_xml
        .map(crate::styles::parse_styles_runtime_catalog)
        .transpose()?;

    let mut target_levels: BTreeSet<(u64, u8)> = BTreeSet::new();
    let mut target_style_ids: BTreeSet<String> = BTreeSet::new();

    if let Some(raw_sid) = target_style_id {
        let resolved_sid = styles_xml
            .and_then(|sx| crate::styles::resolve_style_id(sx, raw_sid))
            .unwrap_or_else(|| raw_sid.to_string());
        target_style_ids.insert(raw_sid.to_string());
        target_style_ids.insert(resolved_sid.clone());
        if let Some(ref cat) = styles_cat {
            let eff = cat.resolve(&resolved_sid);
            if let Some(nid) = eff.num_id.filter(|&n| n > 0) {
                if let Some(&abs_id) = nmap.num_to_abstract.get(&nid) {
                    target_levels.insert((abs_id, eff.ilvl.unwrap_or(0)));
                }
            }
        }
    }

    if !target_paras.is_empty() {
        let idx = DocumentIndex::parse(doc_xml)?;
        let wanted: BTreeSet<usize> = target_paras.iter().copied().collect();
        for p in &idx.paragraphs {
            if !wanted.contains(&p.index) {
                continue;
            }
            let p_xml = p.span.slice(doc_xml);
            let (inline_nid, inline_ilvl, inline_ol) = extract_inline_para_num_pr(p_xml);
            let effective_sid = p.style.as_deref().or_else(|| {
                styles_cat
                    .as_ref()
                    .and_then(|c| c.default_paragraph_style_id.as_deref())
            });

            let style_eff = styles_cat
                .as_ref()
                .zip(effective_sid)
                .map(|(cat, sid)| cat.resolve(sid));
            let is_heading = inline_ol.is_some_and(|l| l <= 8)
                || effective_sid.is_some_and(|sid| {
                    styles_cat
                        .as_ref()
                        .map(|c| c.is_heading_style(sid))
                        .unwrap_or_else(|| {
                            crate::stats::infer_heading_level_from_name(sid).is_some()
                        })
                });

            if !is_heading {
                continue;
            }

            if let Some(sid) = effective_sid {
                target_style_ids.insert(sid.to_string());
            }

            let eff_nid = inline_nid.or_else(|| style_eff.as_ref().and_then(|s| s.num_id));
            let eff_ilvl = inline_ilvl
                .or_else(|| style_eff.as_ref().and_then(|s| s.ilvl))
                .unwrap_or(0);
            if let Some(nid) = eff_nid.filter(|&n| n > 0) {
                if let Some(&abs_id) = nmap.num_to_abstract.get(&nid) {
                    target_levels.insert((abs_id, eff_ilvl));
                }
            }
        }
    }

    // Also include abstractNum levels directly bound via <w:lvl><w:pStyle w:val="..."/>.
    let target_style_keys: BTreeSet<String> = target_style_ids
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    for ((abs_id, ilvl), info) in &nmap.abstract_levels {
        if let Some(ref ps) = info.p_style {
            if target_style_keys.contains(&ps.trim().to_ascii_lowercase()) {
                target_levels.insert((*abs_id, *ilvl));
            }
        }
    }

    if target_levels.is_empty() {
        return Ok((numbering_xml.to_string(), NumberingSyncReport::default()));
    }

    // Patch matching <w:lvl> elements inside <w:abstractNum> via PatchSet.
    let mut patches = PatchSet::new();
    let mut updated_abs: BTreeSet<u64> = BTreeSet::new();
    let mut levels_updated = 0usize;

    let mut reader = Reader::from_str(numbering_xml);
    reader.config_mut().trim_text(false);
    let mut cur_abs_id: Option<u64> = None;
    let mut cur_lvl_info: Option<(u64, u8, usize)> = None; // (abs_id, ilvl, open_start)
    let mut lvl_depth = 0usize;
    let mut rpr_start: Option<usize> = None;
    let mut rpr_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid numbering.xml: {e}")))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if cur_lvl_info.is_some() {
                    lvl_depth += 1;
                    if lvl_depth == 2 && qn.as_ref() == "w:rPr" && rpr_span.is_none() {
                        rpr_start = Some(ev_start);
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:abstractNum" => {
                        cur_abs_id = read_attr_u64_unescaped(e, "w:abstractNumId");
                    }
                    "w:lvl" => {
                        if let Some(abs_id) = cur_abs_id
                            && let Some(ilvl) = read_attr_u64_unescaped(e, "w:ilvl")
                                .and_then(|v| u8::try_from(v).ok())
                            && target_levels.contains(&(abs_id, ilvl))
                        {
                            cur_lvl_info = Some((abs_id, ilvl, ev_start));
                            lvl_depth = 1;
                            rpr_start = None;
                            rpr_span = None;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if let Some((abs_id, ilvl, _)) = cur_lvl_info {
                    if lvl_depth == 1 && qn.as_ref() == "w:rPr" && rpr_span.is_none() {
                        rpr_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                    let _ = (abs_id, ilvl);
                } else if qn.as_ref() == "w:lvl" {
                    if let Some(abs_id) = cur_abs_id {
                        if let Some(ilvl) =
                            read_attr_u64_unescaped(e, "w:ilvl").and_then(|v| u8::try_from(v).ok())
                        {
                            if target_levels.contains(&(abs_id, ilvl)) {
                                let new_rpr = crate::format::patch_rpr_xml("<w:rPr/>", spec)?;
                                if new_rpr != "<w:rPr></w:rPr>" {
                                    let open = numbering_xml[ev_start..ev_end]
                                        .trim_end_matches("/>")
                                        .trim_end();
                                    patches.replace(
                                        ByteSpan {
                                            start: ev_start,
                                            end: ev_end,
                                        },
                                        format!("{open}>{new_rpr}</w:lvl>"),
                                    );
                                    updated_abs.insert(abs_id);
                                    levels_updated += 1;
                                }
                            }
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if let Some((abs_id, _ilvl, _)) = cur_lvl_info {
                    if lvl_depth == 2 && qn.as_ref() == "w:rPr" {
                        if let Some(st) = rpr_start.take() {
                            rpr_span = Some(ByteSpan {
                                start: st,
                                end: ev_end,
                            });
                        }
                    }
                    lvl_depth = lvl_depth.saturating_sub(1);
                    if lvl_depth == 0 {
                        cur_lvl_info = None;
                        if let Some(sp) = rpr_span.take() {
                            let existing = sp.slice(numbering_xml);
                            let new_rpr = crate::format::patch_rpr_xml(existing, spec)?;
                            if new_rpr != existing {
                                patches.replace(sp, new_rpr);
                                updated_abs.insert(abs_id);
                                levels_updated += 1;
                            }
                        } else {
                            let new_rpr = crate::format::patch_rpr_xml("<w:rPr/>", spec)?;
                            if new_rpr != "<w:rPr></w:rPr>" {
                                patches.insert_at(ev_start, new_rpr);
                                updated_abs.insert(abs_id);
                                levels_updated += 1;
                            }
                        }
                    }
                    continue;
                }
                if qn.as_ref() == "w:abstractNum" {
                    cur_abs_id = None;
                }
            }
            _ => {}
        }
    }

    let updated = if patches.is_empty() {
        numbering_xml.to_string()
    } else {
        let res = patches.apply(numbering_xml)?;
        verify_well_formed_xml(&res)?;
        res
    };

    Ok((
        updated,
        NumberingSyncReport {
            abstract_num_ids_updated: updated_abs.into_iter().collect(),
            levels_updated,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_multilevel_outline_and_bullet_lists_and_lists_paragraphs() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Methods</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="t" Target="styles.xml"/></Relationships>"#;

        let items = vec![
            ListItemInput {
                text: "Data preprocessing".into(),
                level: 0,
            },
            ListItemInput {
                text: "Regridding to 1 degree".into(),
                level: 1,
            },
            ListItemInput {
                text: "Monthly anomalies".into(),
                level: 2,
            },
        ];

        let res1 = add_list_items(
            doc,
            None,
            ct,
            rels,
            Some(&ParaSelector::Index(0)),
            &items,
            ListKind::Outline,
        )
        .unwrap();
        verify_well_formed_xml(&res1.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res1.updated_numbering_xml).unwrap();
        verify_well_formed_xml(&res1.updated_content_types_xml).unwrap();
        verify_well_formed_xml(&res1.updated_rels_xml).unwrap();

        assert_eq!(res1.num_id, 1);
        assert_eq!(res1.abstract_num_id, 0);
        assert_eq!(res1.items_inserted, 3);
        assert_eq!(res1.first_para_idx, 1);
        assert!(
            res1.updated_numbering_xml
                .contains(r#"<w:lvlText w:val="%1.%2"/>"#)
        );
        assert!(
            res1.updated_content_types_xml
                .contains(r#"PartName="/word/numbering.xml""#)
        );
        assert!(res1.updated_rels_xml.contains(r#"Target="numbering.xml""#));

        // Append a second list (Bullet) reusing existing numbering.xml, content_types, and rels idempotently
        let bullet_items = vec![ListItemInput {
            text: "Bullet note".into(),
            level: 0,
        }];
        let res2 = add_list_items(
            &res1.updated_doc_xml,
            Some(&res1.updated_numbering_xml),
            &res1.updated_content_types_xml,
            &res1.updated_rels_xml,
            None,
            &bullet_items,
            ListKind::Bullet,
        )
        .unwrap();
        verify_well_formed_xml(&res2.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res2.updated_numbering_xml).unwrap();
        assert_eq!(res2.num_id, 2);
        assert_eq!(res2.abstract_num_id, 1);
        // Verify all <w:abstractNum> precede <w:num> in updated numbering.xml
        assert!(
            res2.updated_numbering_xml
                .rfind("</w:abstractNum>")
                .unwrap()
                < res2.updated_numbering_xml.find("<w:num ").unwrap()
        );
        // Registration is idempotent
        assert_eq!(
            res2.updated_content_types_xml,
            res1.updated_content_types_xml
        );
        assert_eq!(res2.updated_rels_xml, res1.updated_rels_xml);

        let listed =
            list_numbered_paragraphs(&res2.updated_doc_xml, Some(&res2.updated_numbering_xml))
                .unwrap();
        assert_eq!(listed.len(), 4);
        assert_eq!(listed[0].num_id, 1);
        assert_eq!(listed[0].ilvl, 0);
        assert_eq!(listed[0].num_fmt.as_deref(), Some("decimal"));
        assert_eq!(listed[1].ilvl, 1);
        assert_eq!(listed[2].ilvl, 2);
        assert_eq!(listed[3].num_id, 2);
        assert_eq!(listed[3].num_fmt.as_deref(), Some("bullet"));
        assert_eq!(listed[3].text, "Bullet note");
    }

    #[test]
    fn list_continuation_restart_and_range_rebind_work() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="t" Target="styles.xml"/></Relationships>"#;

        let items1 = vec![
            ListItemInput {
                text: "First".into(),
                level: 0,
            },
            ListItemInput {
                text: "Second".into(),
                level: 0,
            },
        ];
        let r1 = add_list_items(
            doc,
            None,
            ct,
            rels,
            Some(&ParaSelector::Index(0)),
            &items1,
            ListKind::Decimal,
        )
        .unwrap();
        assert_eq!(r1.num_id, 1);

        // Missing num_id errors cleanly
        let err = add_list_items_with_opts(
            &r1.updated_doc_xml,
            Some(&r1.updated_numbering_xml),
            &r1.updated_content_types_xml,
            &r1.updated_rels_xml,
            Some(&ParaSelector::Index(2)),
            &[ListItemInput {
                text: "Bad".into(),
                level: 0,
            }],
            ListKind::Decimal,
            &AddListOptions {
                num_id: Some(99),
                restart: false,
                start: None,
            },
        );
        assert!(err.is_err());

        // Continue existing num_id=1
        let r_cont = add_list_items_with_opts(
            &r1.updated_doc_xml,
            Some(&r1.updated_numbering_xml),
            &r1.updated_content_types_xml,
            &r1.updated_rels_xml,
            Some(&ParaSelector::Index(2)),
            &[ListItemInput {
                text: "Third".into(),
                level: 0,
            }],
            ListKind::Decimal,
            &AddListOptions {
                num_id: Some(1),
                restart: false,
                start: None,
            },
        )
        .unwrap();
        assert_eq!(r_cont.num_id, 1);
        assert_eq!(r_cont.updated_numbering_xml, r1.updated_numbering_xml);

        // Add restarted items referencing num_id=1 with start=1
        let r_restarted = add_list_items_with_opts(
            &r_cont.updated_doc_xml,
            Some(&r_cont.updated_numbering_xml),
            &r_cont.updated_content_types_xml,
            &r_cont.updated_rels_xml,
            Some(&ParaSelector::Index(3)),
            &[
                ListItemInput {
                    text: "Restart A".into(),
                    level: 0,
                },
                ListItemInput {
                    text: "Restart B".into(),
                    level: 0,
                },
            ],
            ListKind::Decimal,
            &AddListOptions {
                num_id: Some(1),
                restart: true,
                start: Some(1),
            },
        )
        .unwrap();
        assert_eq!(r_restarted.num_id, 2);
        assert_eq!(r_restarted.abstract_num_id, 0);
        verify_well_formed_xml(&r_restarted.updated_numbering_xml).unwrap();
        verify_well_formed_xml(&r_restarted.updated_doc_xml).unwrap();
        assert!(
            r_restarted
                .updated_numbering_xml
                .contains(r#"<w:num w:numId="2"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride></w:num>"#)
        );

        // Now rebind existing range p2..p3 (previously num_id=1) onto a fresh restarted numId starting at 5
        let rebound = restart_list_range(
            &r_restarted.updated_doc_xml,
            &r_restarted.updated_numbering_xml,
            2,
            3,
            5,
        )
        .unwrap();
        assert_eq!(rebound.new_num_id, 3);
        assert_eq!(rebound.abstract_num_id, 0);
        assert_eq!(rebound.start, 5);
        assert_eq!(rebound.paragraphs_updated, 2);
        verify_well_formed_xml(&rebound.updated_doc_xml).unwrap();
        verify_well_formed_xml(&rebound.updated_numbering_xml).unwrap();
        assert!(
            rebound
                .updated_numbering_xml
                .contains(r#"<w:num w:numId="3"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="5"/></w:lvlOverride></w:num>"#)
        );

        let listed = list_numbered_paragraphs(
            &rebound.updated_doc_xml,
            Some(&rebound.updated_numbering_xml),
        )
        .unwrap();
        assert_eq!(listed.len(), 5);
        assert_eq!(listed[0].num_id, 1); // p1
        assert_eq!(listed[1].num_id, 3); // p2 (rebound)
        assert_eq!(listed[2].num_id, 3); // p3 (rebound)
        assert_eq!(listed[3].num_id, 2); // p4
        assert_eq!(listed[4].num_id, 2); // p5
    }

    #[test]
    fn sync_heading_numbering_fonts_updates_direct_style_and_lvl_pstyle_in_schema_order() {
        let styles_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc_xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/><w:numPr><w:ilvl w:val="1"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>1.1 Methods</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="9"/></w:numPr></w:pPr><w:r><w:t>Regular list item</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let numbering_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:abstractNum w:abstractNumId="5">"#,
            r#"<w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:pStyle w:val="Heading1"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="432" w:hanging="432"/></w:pPr><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:color w:val="444444"/><w:sz w:val="24"/></w:rPr></w:lvl>"#,
            r#"<w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:pStyle w:val="Heading2"/><w:lvlText w:val="%1.%2"/></w:lvl>"#,
            r#"</w:abstractNum>"#,
            r#"<w:abstractNum w:abstractNumId="9">"#,
            r#"<w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:lvl>"#,
            r#"</w:abstractNum>"#,
            r#"<w:num w:numId="2"><w:abstractNumId w:val="5"/></w:num>"#,
            r#"<w:num w:numId="9"><w:abstractNumId w:val="9"/></w:num>"#,
            r#"</w:numbering>"#,
        );

        let spec = TextFormatSpec {
            font: Some("Times New Roman".to_string()),
            east_asia: Some("黑体".to_string()),
            size_pt: Some(14.0),
            color: Some("000000".to_string()),
            bold: Some(true),
            ..Default::default()
        };

        // Sync both Heading1 (by style) and Heading2 (by para idx 1), leaving Normal list (para 2) untouched.
        let (updated_nxml, rep) = sync_heading_numbering_fonts(
            doc_xml,
            numbering_xml,
            Some(styles_xml),
            &[0, 1, 2],
            Some("Heading1"),
            &spec,
        )
        .unwrap();

        assert_eq!(rep.abstract_num_ids_updated, vec![5]);
        assert_eq!(rep.levels_updated, 2);

        let nmap = inspect_numbering_map(&updated_nxml).unwrap();
        for ilvl in [0u8, 1u8] {
            let lvl = nmap.abstract_levels.get(&(5, ilvl)).unwrap();
            assert_eq!(lvl.font_ascii.as_deref(), Some("Times New Roman"));
            assert_eq!(lvl.font_east_asia.as_deref(), Some("黑体"));
            assert_eq!(lvl.size_half_pt, Some(28));
            assert_eq!(lvl.color.as_deref(), Some("000000"));
            assert_eq!(lvl.bold, Some(true));
        }

        // Untouched regular list stays Calibri!
        let list_lvl = nmap.abstract_levels.get(&(9, 0)).unwrap();
        assert_eq!(list_lvl.font_ascii.as_deref(), Some("Calibri"));
        assert_eq!(list_lvl.bold, None);

        // CT_Lvl (<w:pStyle> ... <w:pPr> <w:rPr>) & CT_RPr (<w:rFonts> <w:b/> <w:color> <w:sz>) schema order.
        let lvl0_start = updated_nxml.find(r#"<w:lvl w:ilvl="0">"#).unwrap();
        let lvl0_end = updated_nxml[lvl0_start..].find("</w:lvl>").unwrap() + lvl0_start;
        let lvl0 = &updated_nxml[lvl0_start..lvl0_end];
        assert!(lvl0.find("<w:pPr>").unwrap() < lvl0.find("<w:rPr>").unwrap());
        let rpr0 = &lvl0[lvl0.find("<w:rPr>").unwrap()..];
        assert!(rpr0.find("<w:rFonts ").unwrap() < rpr0.find("<w:b/>").unwrap());
        assert!(rpr0.find("<w:b/>").unwrap() < rpr0.find("<w:color ").unwrap());
        assert!(rpr0.find("<w:color ").unwrap() < rpr0.find("<w:sz ").unwrap());
    }

    #[test]
    fn issue_394_list_append_ignores_sectpr_change_and_inline_sectpr() {
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="t" Target="styles.xml"/></Relationships>"#;
        let items = vec![ListItemInput {
            text: "Appended item".into(),
            level: 0,
        }];

        // 1. Trailing <w:sectPr> with <w:sectPrChange><w:sectPr> inserts before outer <w:sectPr>
        let doc_change = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/><w:sectPrChange w:id="7" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let res_change =
            add_list_items(doc_change, None, ct, rels, None, &items, ListKind::Bullet).unwrap();
        assert_eq!(res_change.first_para_idx, 1);
        verify_well_formed_xml(&res_change.updated_doc_xml).unwrap();
        let item_pos = res_change.updated_doc_xml.find("Appended item").unwrap();
        let sect_pos = res_change
            .updated_doc_xml
            .find(r#"<w:sectPr><w:pgSz w:w="11906""#)
            .unwrap();
        assert!(item_pos < sect_pos, "{}", res_change.updated_doc_xml);

        // 2. Inline <w:pPr><w:sectPr> with no trailing body <w:sectPr> inserts before </w:body>
        let doc_inline = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Sec 2</w:t></w:r></w:p></w:body></w:document>"#,
        );
        let res_inline =
            add_list_items(doc_inline, None, ct, rels, None, &items, ListKind::Decimal).unwrap();
        assert_eq!(res_inline.first_para_idx, 2);
        verify_well_formed_xml(&res_inline.updated_doc_xml).unwrap();
        let parsed = DocumentIndex::parse(&res_inline.updated_doc_xml).unwrap();
        assert_eq!(parsed.paragraphs.len(), 3);
        assert_eq!(parsed.paragraphs[2].final_text, "Appended item");
    }
}
