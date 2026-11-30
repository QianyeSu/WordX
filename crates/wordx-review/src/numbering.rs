use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_attr,
    extract_para_style_template,
};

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

#[derive(Default)]
struct NumberingLookup {
    num_to_abstract: HashMap<u64, u64>,
    abstract_lvl_fmt: HashMap<(u64, u8), String>,
}

fn parse_numbering_lookup(numbering_xml: &str) -> Result<NumberingLookup, ReviewError> {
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
                b"w:abstractNum" => {
                    cur_abs_id = attr_u64(e, b"w:abstractNumId");
                }
                b"w:lvl" if cur_abs_id.is_some() => {
                    cur_ilvl = attr_u64(e, b"w:ilvl").and_then(|v| u8::try_from(v).ok());
                }
                b"w:num" => {
                    cur_num_id = attr_u64(e, b"w:numId");
                }
                b"w:numFmt" => {
                    if let (Some(abs), Some(ilvl), Some(fmt)) =
                        (cur_abs_id, cur_ilvl, attr_str_val(e, b"w:val"))
                    {
                        out.abstract_lvl_fmt.insert((abs, ilvl), fmt);
                    }
                }
                b"w:abstractNumId" => {
                    if let (Some(nid), Some(abs)) = (cur_num_id, attr_u64(e, b"w:val")) {
                        out.num_to_abstract.insert(nid, abs);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                b"w:numFmt" => {
                    if let (Some(abs), Some(ilvl), Some(fmt)) =
                        (cur_abs_id, cur_ilvl, attr_str_val(e, b"w:val"))
                    {
                        out.abstract_lvl_fmt.insert((abs, ilvl), fmt);
                    }
                }
                b"w:abstractNumId" => {
                    if let (Some(nid), Some(abs)) = (cur_num_id, attr_u64(e, b"w:val")) {
                        out.num_to_abstract.insert(nid, abs);
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:abstractNum" => {
                    cur_abs_id = None;
                    cur_ilvl = None;
                }
                b"w:lvl" => cur_ilvl = None,
                b"w:num" => cur_num_id = None,
                _ => {}
            },
            _ => {}
        }
    }

    Ok(out)
}

fn attr_str_val(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(String::from_utf8_lossy(&attr.value).into_owned());
        }
    }
    None
}

fn attr_u64(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<u64> {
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

    let mut result = Vec::new();
    let mut fallback_depth = 0usize;
    let mut p_stack: Vec<(usize, Option<u64>, Option<u8>, bool, bool)> = Vec::new();
    let mut next_para_idx = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        p_stack.push((idx, None, None, false, false));
                    }
                    b"w:pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.3 = true;
                        }
                    }
                    b"w:numPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.3 {
                                p.4 = true;
                            }
                        }
                    }
                    b"w:ilvl" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.4 {
                                p.2 = attr_u64(e, b"w:val").and_then(|v| u8::try_from(v).ok());
                            }
                        }
                    }
                    b"w:numId" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.4 {
                                p.1 = attr_u64(e, b"w:val");
                            }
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
                    b"w:p" => {
                        next_para_idx += 1;
                    }
                    b"w:ilvl" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.4 {
                                p.2 = attr_u64(e, b"w:val").and_then(|v| u8::try_from(v).ok());
                            }
                        }
                    }
                    b"w:numId" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.4 {
                                p.1 = attr_u64(e, b"w:val");
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:numPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.4 = false;
                        }
                    }
                    b"w:pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.3 = false;
                            p.4 = false;
                        }
                    }
                    b"w:p" => {
                        if let Some((idx, num_id_opt, ilvl_opt, _, _)) = p_stack.pop() {
                            if let Some(num_id) = num_id_opt.filter(|&id| id > 0) {
                                let ilvl = ilvl_opt.unwrap_or(0);
                                let abs_id = lookup.num_to_abstract.get(&num_id).copied();
                                let num_fmt = abs_id
                                    .and_then(|aid| lookup.abstract_lvl_fmt.get(&(aid, ilvl)).cloned());
                                let text = index
                                    .paragraphs
                                    .get(idx)
                                    .map(|p| p.final_text.clone())
                                    .unwrap_or_default();
                                result.push(NumberedParaInfo {
                                    para_idx: idx,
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
    let mut close_offset = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Override" {
                    if attr_str_val(e, b"PartName")
                        .is_some_and(|p| p.eq_ignore_ascii_case("/word/numbering.xml"))
                    {
                        return Ok((ct_xml.to_string(), false));
                    }
                }
            }
            Ok(Event::End(ref e)) if e.local_name().as_ref() == b"Types" => {
                close_offset = Some(ev_start);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let insert_at = close_offset
        .ok_or_else(|| ReviewError::Xml("missing </Types> in [Content_Types].xml".into()))?;
    let override_tag = format!(
        r#"<Override PartName="/word/numbering.xml" ContentType="{NUMBERING_CONTENT_TYPE}"/>"#
    );
    let mut patches = PatchSet::new();
    patches.insert_at(insert_at, override_tag);
    let updated = patches.apply(ct_xml)?;
    Ok((updated, true))
}

/// Ensures `word/_rels/document.xml.rels` links `numbering.xml` via `PatchSet`.
pub fn ensure_numbering_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    let mut max_id = 0usize;
    let mut close_offset = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    let mut is_numbering = false;
                    for attr in e.attributes().flatten() {
                        let v = String::from_utf8_lossy(&attr.value);
                        match attr.key.as_ref() {
                            b"Id" => {
                                if let Some(n) = v.strip_prefix("rId").and_then(|s| s.parse().ok())
                                {
                                    max_id = max_id.max(n);
                                }
                            }
                            b"Type" if v == NUMBERING_REL_TYPE => is_numbering = true,
                            b"Target" if v.trim_start_matches('/') == "word/numbering.xml" || v == "numbering.xml" => {
                                is_numbering = true;
                            }
                            _ => {}
                        }
                    }
                    if is_numbering {
                        return Ok((rels_xml.to_string(), false));
                    }
                }
            }
            Ok(Event::End(ref e)) if e.local_name().as_ref() == b"Relationships" => {
                close_offset = Some(ev_start);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let insert_at = close_offset
        .ok_or_else(|| ReviewError::Xml("missing </Relationships> in document.xml.rels".into()))?;
    let rid = format!("rId{}", max_id + 1);
    let rel_tag = format!(
        r#"<Relationship Id="{}" Type="{NUMBERING_REL_TYPE}" Target="numbering.xml"/>"#,
        escape_xml_attr(&rid)
    );
    let mut patches = PatchSet::new();
    patches.insert_at(insert_at, rel_tag);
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

fn upsert_numbering_definition(
    existing_numbering_xml: Option<&str>,
    kind: ListKind,
) -> Result<(String, u64, u64), ReviewError> {
    let Some(xml) = existing_numbering_xml else {
        let abs_id = 0u64;
        let num_id = 1u64;
        let abs_xml = build_abstract_num_xml(abs_id, kind);
        let num_xml = format!(
            r#"<w:num w:numId="{num_id}"><w:abstractNumId w:val="{abs_id}"/></w:num>"#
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
                b"w:abstractNum" => {
                    if let Some(id) = attr_u64(e, b"w:abstractNumId") {
                        max_abs_id = Some(max_abs_id.map_or(id, |m| m.max(id)));
                    }
                }
                b"w:num" => {
                    if first_num_start.is_none() {
                        first_num_start = Some(ev_start);
                    }
                    if let Some(id) = attr_u64(e, b"w:numId") {
                        max_num_id = max_num_id.max(id);
                    }
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                b"w:numbering" => {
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
                b"w:abstractNum" => {
                    if let Some(id) = attr_u64(e, b"w:abstractNumId") {
                        max_abs_id = Some(max_abs_id.map_or(id, |m| m.max(id)));
                    }
                }
                b"w:num" => {
                    if first_num_start.is_none() {
                        first_num_start = Some(ev_start);
                    }
                    if let Some(id) = attr_u64(e, b"w:numId") {
                        max_num_id = max_num_id.max(id);
                    }
                }
                _ => {}
            },
            Event::End(ref e) if e.name().as_ref() == b"w:numbering" => {
                close_offset = Some(ev_start);
            }
            _ => {}
        }
    }

    let abs_id = max_abs_id.map_or(0, |m| m + 1);
    let num_id = max_num_id + 1;
    let abs_xml = build_abstract_num_xml(abs_id, kind);
    let num_xml =
        format!(r#"<w:num w:numId="{num_id}"><w:abstractNumId w:val="{abs_id}"/></w:num>"#);

    let mut patches = PatchSet::new();
    if let Some((span, open_prefix)) = empty_root {
        patches.replace(
            span,
            format!("{open_prefix}>{abs_xml}{num_xml}</w:numbering>"),
        );
    } else {
        let close_pos = close_offset
            .ok_or_else(|| ReviewError::Xml("missing </w:numbering> in word/numbering.xml".into()))?;
        if let Some(num_pos) = first_num_start {
            // Preserve CT_Numbering schema order: all <w:abstractNum> precede all <w:num>.
            patches.insert_at(num_pos, abs_xml);
            patches.insert_at(close_pos, num_xml);
        } else {
            patches.insert_at(close_pos, format!("{abs_xml}{num_xml}"));
        }
    }

    let updated = patches.apply(xml)?;
    Ok((updated, abs_id, num_id))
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
    let (insert_offset, first_para_idx, run_style) = if let Some(sel) = after_para {
        let p = resolve_paragraph(&index, sel)?;
        let tpl = extract_para_style_template(p.span.slice(doc_xml));
        (p.span.end, p.index + 1, tpl.run_style)
    } else {
        let off = doc_xml
            .rfind("<w:sectPr")
            .or_else(|| doc_xml.rfind("</w:body>"))
            .ok_or_else(|| ReviewError::Xml("missing <w:sectPr>/<w:body>".into()))?;
        (off, index.paragraphs.len(), RunStyle::default())
    };

    let (updated_numbering_xml, abstract_num_id, num_id) =
        upsert_numbering_definition(numbering_xml, kind)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_span::verify_well_formed_xml;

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
        assert!(res1.updated_numbering_xml.contains(r#"<w:lvlText w:val="%1.%2"/>"#));
        assert!(res1
            .updated_content_types_xml
            .contains(r#"PartName="/word/numbering.xml""#));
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
            res2.updated_numbering_xml.rfind("</w:abstractNum>").unwrap()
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
}
