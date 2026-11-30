use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, escape_xml_attr, escape_xml_text};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::format::{AlignKind, LineSpacingSpec, normalize_color, pt_to_half_pt};

/// Style definition parsed from `word/styles.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleDef {
    pub style_id: String,
    pub style_type: String,
    pub name: Option<String>,
    pub based_on: Option<String>,
    pub is_default: bool,
}

/// Specification for creating or updating a named style in `word/styles.xml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StyleSpec {
    pub style_id: String,
    pub style_type: String,
    pub name: Option<String>,
    pub based_on: Option<String>,
    pub font: Option<String>,
    pub east_asia_font: Option<String>,
    pub size_pt: Option<f32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub color: Option<String>,
    pub align: Option<AlignKind>,
    pub line_spacing: Option<LineSpacingSpec>,
    pub space_before_twips: Option<u32>,
    pub space_after_twips: Option<u32>,
    pub first_line_twips: Option<u32>,
}

/// Supported Word table-of-contents / list-of-figures / list-of-tables fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TocKind {
    Toc,
    Tof,
    Lot,
}

impl TocKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "toc" | "contents" => Ok(Self::Toc),
            "tof" | "figures" | "figure" => Ok(Self::Tof),
            "lot" | "tables" | "table" => Ok(Self::Lot),
            other => Err(ReviewError::Edit(format!(
                "unsupported TOC kind '{other}' (expected toc, tof, or lot)"
            ))),
        }
    }

    pub fn field_instruction(self) -> &'static str {
        match self {
            Self::Toc => r#" TOC \o "1-3" \h \z \u "#,
            Self::Tof => r#" TOC \h \z \c "Figure" "#,
            Self::Lot => r#" TOC \h \z \c "Table" "#,
        }
    }
}

const STYLE_ALIAS_GROUPS: &[&[&str]] = &[
    &["标题 1", "标题1", "heading 1", "heading1"],
    &["标题 2", "标题2", "heading 2", "heading2"],
    &["标题 3", "标题3", "heading 3", "heading3"],
    &["标题 4", "标题4", "heading 4", "heading4"],
    &["标题", "title"],
    &["副标题", "subtitle"],
    &["正文", "normal"],
    &["题注", "caption"],
    &["参考文献", "bibliography", "references"],
    &["摘要", "abstract"],
    &["关键词", "keywords"],
    &["目录 1", "toc 1", "toc1"],
    &["目录 2", "toc 2", "toc2"],
    &["目录 3", "toc 3", "toc3"],
    &["页眉", "header"],
    &["页脚", "footer"],
    &["脚注文本", "footnote text", "footnotetext"],
    &["尾注文本", "endnote text", "endnotetext"],
];

fn normalize_style_key(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

fn read_attr(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            if let Ok(v) = attr.unescape_value() {
                return Some(v.into_owned());
            }
        }
    }
    None
}

/// Parses all `<w:style>` entries from `word/styles.xml`.
pub fn list_styles(styles_xml: &str) -> Result<Vec<StyleDef>, ReviewError> {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut styles = Vec::new();
    let mut in_style = false;
    let mut style_depth = 0usize;
    let mut cur_id = String::new();
    let mut cur_type = String::new();
    let mut cur_default = false;
    let mut cur_name: Option<String> = None;
    let mut cur_based_on: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"w:style" && !in_style {
                    in_style = true;
                    style_depth = 1;
                    cur_id = read_attr(e, b"w:styleId").unwrap_or_default();
                    cur_type = read_attr(e, b"w:type").unwrap_or_default();
                    cur_default = read_attr(e, b"w:default")
                        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on"));
                    cur_name = None;
                    cur_based_on = None;
                } else if in_style {
                    style_depth += 1;
                    if style_depth == 2 {
                        match qn.as_ref() {
                            b"w:name" => cur_name = read_attr(e, b"w:val"),
                            b"w:basedOn" => cur_based_on = read_attr(e, b"w:val"),
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"w:style" && !in_style {
                    let id = read_attr(e, b"w:styleId").unwrap_or_default();
                    if !id.is_empty() {
                        styles.push(StyleDef {
                            style_id: id,
                            style_type: read_attr(e, b"w:type").unwrap_or_default(),
                            name: None,
                            based_on: None,
                            is_default: read_attr(e, b"w:default")
                                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
                        });
                    }
                } else if in_style && style_depth == 1 {
                    match qn.as_ref() {
                        b"w:name" => cur_name = read_attr(e, b"w:val"),
                        b"w:basedOn" => cur_based_on = read_attr(e, b"w:val"),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(_)) if in_style => {
                style_depth -= 1;
                if style_depth == 0 {
                    in_style = false;
                    if !cur_id.is_empty() {
                        styles.push(StyleDef {
                            style_id: std::mem::take(&mut cur_id),
                            style_type: std::mem::take(&mut cur_type),
                            name: cur_name.take(),
                            based_on: cur_based_on.take(),
                            is_default: cur_default,
                        });
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(styles)
}

/// Resolves a requested style ID or display name (supporting bidirectional Chinese<->English
/// academic aliases such as `标题 1` <-> `Heading 1`/`Heading1`, `正文` <-> `Normal`,
/// `题注` <-> `Caption`, `参考文献` <-> `Bibliography`/`References`) to the document's
/// actual `w:styleId`.
pub fn resolve_style_id(styles_xml: &str, requested: &str) -> Option<String> {
    let styles = list_styles(styles_xml).ok()?;
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Exact styleId match, then case-insensitive styleId match.
    if let Some(s) = styles.iter().find(|s| s.style_id == trimmed) {
        return Some(s.style_id.clone());
    }
    let req_norm = normalize_style_key(trimmed);
    if let Some(s) = styles
        .iter()
        .find(|s| normalize_style_key(&s.style_id) == req_norm)
    {
        return Some(s.style_id.clone());
    }

    // 2. Exact name match, then case-insensitive name match.
    if let Some(s) = styles
        .iter()
        .find(|s| s.name.as_deref() == Some(trimmed))
    {
        return Some(s.style_id.clone());
    }
    if let Some(s) = styles.iter().find(|s| {
        s.name
            .as_deref()
            .is_some_and(|n| normalize_style_key(n) == req_norm)
    }) {
        return Some(s.style_id.clone());
    }

    // 3. Bidirectional Chinese <-> English alias resolution.
    let req_compact = req_norm.replace(' ', "");
    for group in STYLE_ALIAS_GROUPS {
        let in_group = group.iter().any(|alias| {
            let a_norm = normalize_style_key(alias);
            a_norm == req_norm || a_norm.replace(' ', "") == req_compact
        });
        if !in_group {
            continue;
        }
        // Prefer styleId match across group aliases, then name match.
        for alias in *group {
            let a_norm = normalize_style_key(alias);
            let a_compact = a_norm.replace(' ', "");
            if let Some(s) = styles.iter().find(|s| {
                let id_n = normalize_style_key(&s.style_id);
                id_n == a_norm || id_n.replace(' ', "") == a_compact
            }) {
                return Some(s.style_id.clone());
            }
        }
        for alias in *group {
            let a_norm = normalize_style_key(alias);
            let a_compact = a_norm.replace(' ', "");
            if let Some(s) = styles.iter().find(|s| {
                s.name.as_deref().is_some_and(|n| {
                    let nn = normalize_style_key(n);
                    nn == a_norm || nn.replace(' ', "") == a_compact
                })
            }) {
                return Some(s.style_id.clone());
            }
        }
    }

    None
}

fn find_style_span(styles_xml: &str, style_id: &str) -> Result<Option<ByteSpan>, ReviewError> {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut target_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 1 && e.name().as_ref() == b"w:style" {
                    if read_attr(e, b"w:styleId").as_deref() == Some(style_id) {
                        target_start = Some(ev_start);
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1 && e.name().as_ref() == b"w:style" {
                    if read_attr(e, b"w:styleId").as_deref() == Some(style_id) {
                        return Ok(Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        }));
                    }
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 1 && e.name().as_ref() == b"w:style" {
                    if let Some(st) = target_start.take() {
                        return Ok(Some(ByteSpan {
                            start: st,
                            end: ev_end,
                        }));
                    }
                }
            }
            _ => {}
        }
    }

    Ok(None)
}

fn find_styles_close_offset(styles_xml: &str) -> Option<usize> {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:styles" => {
                return Some(ev_start);
            }
            _ => {}
        }
    }
    None
}

fn build_style_ppr_inner(spec: &StyleSpec) -> String {
    let mut out = String::new();
    if spec.line_spacing.is_some()
        || spec.space_before_twips.is_some()
        || spec.space_after_twips.is_some()
    {
        let mut attrs = Vec::new();
        if let Some(b) = spec.space_before_twips {
            attrs.push(format!(r#"w:before="{b}""#));
        }
        if let Some(a) = spec.space_after_twips {
            attrs.push(format!(r#"w:after="{a}""#));
        }
        if let Some(ls) = spec.line_spacing {
            match ls {
                LineSpacingSpec::Multiple(m) => {
                    let val = (m * 240.0).round() as u32;
                    attrs.push(format!(r#"w:line="{val}" w:lineRule="auto""#));
                }
                LineSpacingSpec::ExactPt(pt) => {
                    let val = (pt * 20.0).round() as u32;
                    attrs.push(format!(r#"w:line="{val}" w:lineRule="exact""#));
                }
                LineSpacingSpec::AtLeastPt(pt) => {
                    let val = (pt * 20.0).round() as u32;
                    attrs.push(format!(r#"w:line="{val}" w:lineRule="atLeast""#));
                }
            }
        }
        out.push_str(&format!("<w:spacing {}/>", attrs.join(" ")));
    }
    if let Some(fl) = spec.first_line_twips {
        out.push_str(&format!(r#"<w:ind w:firstLine="{fl}"/>"#));
    }
    if let Some(al) = spec.align {
        let jc = match al {
            AlignKind::Left => "left",
            AlignKind::Center => "center",
            AlignKind::Right => "right",
            AlignKind::Both => "both",
        };
        out.push_str(&format!(r#"<w:jc w:val="{jc}"/>"#));
    }
    out
}

fn build_style_rpr_inner(spec: &StyleSpec) -> Result<String, ReviewError> {
    let mut out = String::new();
    if spec.font.is_some() || spec.east_asia_font.is_some() {
        let mut attrs = Vec::new();
        if let Some(ref f) = spec.font {
            let ef = escape_xml_attr(f);
            attrs.push(format!(r#"w:ascii="{ef}" w:hAnsi="{ef}" w:cs="{ef}""#));
        }
        if let Some(ref ea) = spec.east_asia_font {
            attrs.push(format!(r#"w:eastAsia="{}""#, escape_xml_attr(ea)));
        }
        out.push_str(&format!("<w:rFonts {}/>", attrs.join(" ")));
    }
    if let Some(b) = spec.bold {
        if b {
            out.push_str("<w:b/><w:bCs/>");
        } else {
            out.push_str(r#"<w:b w:val="0"/><w:bCs w:val="0"/>"#);
        }
    }
    if let Some(i) = spec.italic {
        if i {
            out.push_str("<w:i/><w:iCs/>");
        } else {
            out.push_str(r#"<w:i w:val="0"/><w:iCs w:val="0"/>"#);
        }
    }
    if let Some(ref c) = spec.color {
        let hex = normalize_color(c)?;
        out.push_str(&format!(r#"<w:color w:val="{}"/>"#, escape_xml_attr(&hex)));
    }
    if let Some(pt) = spec.size_pt {
        let hp = pt_to_half_pt(pt);
        out.push_str(&format!(r#"<w:sz w:val="{hp}"/><w:szCs w:val="{hp}"/>"#));
    }
    Ok(out)
}

fn build_new_style_xml(spec: &StyleSpec) -> Result<String, ReviewError> {
    let st_type = if spec.style_type.trim().is_empty() {
        "paragraph"
    } else {
        spec.style_type.trim()
    };
    let name = spec.name.as_deref().unwrap_or(&spec.style_id);
    let mut xml = format!(
        r#"<w:style w:type="{}" w:styleId="{}"><w:name w:val="{}"/>"#,
        escape_xml_attr(st_type),
        escape_xml_attr(&spec.style_id),
        escape_xml_attr(name)
    );
    if let Some(ref base) = spec.based_on {
        xml.push_str(&format!(r#"<w:basedOn w:val="{}"/>"#, escape_xml_attr(base)));
    }
    xml.push_str("<w:qFormat/>");
    let ppr_inner = build_style_ppr_inner(spec);
    if !ppr_inner.is_empty() {
        xml.push_str(&format!("<w:pPr>{ppr_inner}</w:pPr>"));
    }
    let rpr_inner = build_style_rpr_inner(spec)?;
    if !rpr_inner.is_empty() {
        xml.push_str(&format!("<w:rPr>{rpr_inner}</w:rPr>"));
    }
    xml.push_str("</w:style>");
    Ok(xml)
}

/// Creates a new named style or updates an existing `<w:style>` in `word/styles.xml`
/// via `PatchSet`.
pub fn create_or_update_style(styles_xml: &str, spec: &StyleSpec) -> Result<String, ReviewError> {
    if spec.style_id.trim().is_empty() {
        return Err(ReviewError::Edit("style_id cannot be empty".to_string()));
    }
    let style_type = if spec.style_type.trim().is_empty() {
        "paragraph"
    } else {
        spec.style_type.trim()
    };
    if !matches!(style_type, "paragraph" | "character" | "table" | "numbering") {
        return Err(ReviewError::Edit(format!(
            "invalid style_type '{style_type}' (expected paragraph, character, table, or numbering)"
        )));
    }

    let mut patches = PatchSet::new();
    if let Some(existing_span) = find_style_span(styles_xml, &spec.style_id)? {
        let existing = existing_span.slice(styles_xml);
        let merged = merge_existing_style(existing, spec)?;
        patches.replace(existing_span, merged);
    } else {
        let close_pos = find_styles_close_offset(styles_xml).ok_or_else(|| {
            ReviewError::Edit("missing </w:styles> closing tag in styles.xml".to_string())
        })?;
        let new_style = build_new_style_xml(spec)?;
        patches.insert_at(close_pos, new_style);
    }

    Ok(patches.apply(styles_xml)?)
}

fn merge_existing_style(existing_style_xml: &str, spec: &StyleSpec) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(existing_style_xml);
    reader.config_mut().trim_text(false);

    let mut open_tag = String::new();
    let mut children: Vec<(String, String)> = Vec::new();
    let mut depth = 0usize;
    let mut child_start = 0usize;
    let mut child_name = String::new();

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
                    open_tag = existing_style_xml[ev_start..ev_end].to_string();
                } else if depth == 1 {
                    child_start = ev_start;
                    child_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if depth == 0 && name == "w:style" {
                    open_tag = existing_style_xml[ev_start..ev_end]
                        .trim_end_matches("/>")
                        .trim_end()
                        .to_string()
                        + ">";
                    break;
                } else if depth == 1 {
                    children.push((name, existing_style_xml[ev_start..ev_end].to_string()));
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    children.push((
                        std::mem::take(&mut child_name),
                        existing_style_xml[child_start..ev_end].to_string(),
                    ));
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    fn style_child_rank(name: &str) -> u8 {
        match name {
            "w:name" => 1,
            "w:aliases" => 2,
            "w:basedOn" => 3,
            "w:next" => 4,
            "w:link" => 5,
            "w:autoRedefine" => 6,
            "w:hidden" => 7,
            "w:uiPriority" => 8,
            "w:semiHidden" => 9,
            "w:unhideWhenUsed" => 10,
            "w:qFormat" => 11,
            "w:rsid" => 12,
            "w:pPr" => 20,
            "w:rPr" => 21,
            "w:tblPr" => 22,
            _ => 15,
        }
    }

    fn upsert_raw(children: &mut Vec<(String, String)>, name: &str, raw: String) {
        if let Some((_, existing_raw)) = children.iter_mut().find(|(n, _)| n == name) {
            *existing_raw = raw;
        } else {
            let rank = style_child_rank(name);
            let pos = children
                .iter()
                .position(|(n, _)| style_child_rank(n) > rank)
                .unwrap_or(children.len());
            children.insert(pos, (name.to_string(), raw));
        }
    }

    if let Some(ref name) = spec.name {
        upsert_raw(
            &mut children,
            "w:name",
            format!(r#"<w:name w:val="{}"/>"#, escape_xml_attr(name)),
        );
    }
    if let Some(ref base) = spec.based_on {
        upsert_raw(
            &mut children,
            "w:basedOn",
            format!(r#"<w:basedOn w:val="{}"/>"#, escape_xml_attr(base)),
        );
    }
    let ppr_inner = build_style_ppr_inner(spec);
    if !ppr_inner.is_empty() {
        upsert_raw(&mut children, "w:pPr", format!("<w:pPr>{ppr_inner}</w:pPr>"));
    }
    let rpr_inner = build_style_rpr_inner(spec)?;
    if !rpr_inner.is_empty() {
        upsert_raw(&mut children, "w:rPr", format!("<w:rPr>{rpr_inner}</w:rPr>"));
    }

    let inner: String = children.into_iter().map(|(_, r)| r).collect();
    Ok(format!("{open_tag}{inner}</w:style>"))
}

fn patch_para_pstyle(para_xml: &str, para_base: usize, style_id: &str, patches: &mut PatchSet) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut p_open_end: Option<usize> = None;
    let mut p_is_empty = false;
    let mut p_open_str = String::new();
    let mut ppr_open_end: Option<usize> = None;
    let mut ppr_span: Option<ByteSpan> = None;
    let mut ppr_is_empty = false;
    let mut ppr_open_str = String::new();
    let mut pstyle_span: Option<ByteSpan> = None;
    let mut ppr_depth = 0usize;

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
                if depth == 0 && qn.as_ref() == b"w:p" {
                    p_open_end = Some(para_base + ev_end);
                } else if depth == 1 && qn.as_ref() == b"w:pPr" && ppr_span.is_none() {
                    ppr_depth = 1;
                    ppr_open_end = Some(para_base + ev_end);
                    ppr_span = Some(ByteSpan {
                        start: para_base + ev_start,
                        end: para_base + ev_end,
                    });
                } else if ppr_depth == 1 && qn.as_ref() == b"w:pStyle" {
                    pstyle_span = Some(ByteSpan {
                        start: para_base + ev_start,
                        end: para_base + ev_end,
                    });
                } else if ppr_depth > 0 {
                    ppr_depth += 1;
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if depth == 0 && qn.as_ref() == b"w:p" {
                    p_is_empty = true;
                    p_open_str = para_xml[ev_start..ev_end].to_string();
                    break;
                } else if depth == 1 && qn.as_ref() == b"w:pPr" && ppr_span.is_none() {
                    ppr_is_empty = true;
                    ppr_open_str = para_xml[ev_start..ev_end].to_string();
                    ppr_span = Some(ByteSpan {
                        start: para_base + ev_start,
                        end: para_base + ev_end,
                    });
                } else if ppr_depth == 1 && qn.as_ref() == b"w:pStyle" {
                    pstyle_span = Some(ByteSpan {
                        start: para_base + ev_start,
                        end: para_base + ev_end,
                    });
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if ppr_depth > 0 {
                    if ppr_depth == 1 && e.name().as_ref() == b"w:pPr" {
                        if let Some(ref mut sp) = ppr_span {
                            sp.end = para_base + ev_end;
                        }
                    }
                    ppr_depth -= 1;
                }
            }
            _ => {}
        }
    }

    let pstyle_tag = format!(r#"<w:pStyle w:val="{}"/>"#, escape_xml_attr(style_id));
    if p_is_empty {
        let prefix = p_open_str.trim_end_matches("/>").trim_end();
        patches.replace(
            ByteSpan {
                start: para_base,
                end: para_base + para_xml.len(),
            },
            format!("{prefix}><w:pPr>{pstyle_tag}</w:pPr></w:p>"),
        );
    } else if let Some(ps_span) = pstyle_span {
        patches.replace(ps_span, pstyle_tag);
    } else if let Some(sp) = ppr_span {
        if ppr_is_empty {
            let prefix = ppr_open_str.trim_end_matches("/>").trim_end();
            patches.replace(sp, format!("{prefix}>{pstyle_tag}</w:pPr>"));
        } else if let Some(open_end) = ppr_open_end {
            patches.insert_at(open_end, pstyle_tag);
        }
    } else if let Some(open_end) = p_open_end {
        patches.insert_at(open_end, format!("<w:pPr>{pstyle_tag}</w:pPr>"));
    }

    Ok(())
}

/// Applies `<w:pStyle w:val="{style_id}"/>` to paragraphs in `[range_start .. range_end)`
/// using `PatchSet`.
pub fn apply_paragraph_style(
    doc_xml: &str,
    range_start: usize,
    range_end: usize,
    style_id: &str,
) -> Result<String, ReviewError> {
    if style_id.trim().is_empty() {
        return Err(ReviewError::Edit("style_id cannot be empty".to_string()));
    }
    if range_start > range_end {
        return Err(ReviewError::Edit(format!(
            "invalid paragraph range {range_start}..{range_end}"
        )));
    }
    let index = DocumentIndex::parse(doc_xml)?;
    if range_start >= index.paragraphs.len() {
        return Err(ReviewError::Edit(format!(
            "range_start p{range_start} out of range (0..{})",
            index.paragraphs.len()
        )));
    }
    if range_start == range_end {
        return Ok(doc_xml.to_string());
    }

    let end = range_end.min(index.paragraphs.len());
    let mut patches = PatchSet::new();
    for para in &index.paragraphs[range_start..end] {
        patch_para_pstyle(para.span.slice(doc_xml), para.span.start, style_id, &mut patches)?;
    }
    Ok(patches.apply(doc_xml)?)
}

/// Strips direct run formatting overrides (`w:b`, `w:i`, `w:color`, `w:sz`, `w:rFonts`,
/// `w:highlight`, etc.) from paragraphs `[range_start .. range_end)` while preserving
/// `<m:oMath>`, `<w:fldChar>` complex fields, footnote/endnote/comment references,
/// drawings, and `<w:vertAlign>` (superscript/subscript).
pub fn clear_direct_formatting(
    doc_xml: &str,
    range_start: usize,
    range_end: usize,
) -> Result<String, ReviewError> {
    if range_start > range_end {
        return Err(ReviewError::Edit(format!(
            "invalid paragraph range {range_start}..{range_end}"
        )));
    }
    let index = DocumentIndex::parse(doc_xml)?;
    if range_start >= index.paragraphs.len() {
        return Err(ReviewError::Edit(format!(
            "range_start p{range_start} out of range (0..{})",
            index.paragraphs.len()
        )));
    }
    if range_start == range_end {
        return Ok(doc_xml.to_string());
    }

    let end = range_end.min(index.paragraphs.len());
    let mut patches = PatchSet::new();

    for para in &index.paragraphs[range_start..end] {
        let p_xml = para.span.slice(doc_xml);
        let p_base = para.span.start;
        let mut reader = Reader::from_str(p_xml);
        reader.config_mut().trim_text(false);

        let mut math_depth = 0usize;
        let mut ppr_depth = 0usize;
        let mut mc_fallback_depth = 0usize;
        let mut fld_depth = 0usize;

        let mut in_run = false;
        let mut run_protected = false;
        let mut rpr_depth = 0usize;
        let mut rpr_start = 0usize;
        let mut vert_align_xml: Option<String> = None;
        let mut run_rpr_target: Option<(ByteSpan, Option<String>)> = None;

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
                    if matches!(qn.as_ref(), b"m:oMath" | b"m:oMathPara") {
                        math_depth += 1;
                        continue;
                    }
                    if math_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == b"w:pPr" && !in_run {
                        ppr_depth += 1;
                        continue;
                    }
                    if ppr_depth > 0 {
                        continue;
                    }

                    match qn.as_ref() {
                        b"w:r" if !in_run => {
                            in_run = true;
                            run_protected = fld_depth > 0;
                            run_rpr_target = None;
                            vert_align_xml = None;
                        }
                        b"w:rPr" if in_run && !run_protected && rpr_depth == 0 => {
                            rpr_depth = 1;
                            rpr_start = p_base + ev_start;
                            vert_align_xml = None;
                        }
                        b"w:vertAlign" if rpr_depth == 1 => {
                            vert_align_xml = Some(p_xml[ev_start..ev_end].to_string());
                        }
                        b"w:footnoteReference"
                        | b"w:endnoteReference"
                        | b"w:commentReference"
                        | b"w:drawing"
                        | b"w:pict"
                        | b"w:instrText"
                            if in_run =>
                        {
                            run_protected = true;
                        }
                        _ if rpr_depth > 0 => rpr_depth += 1,
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if mc_fallback_depth > 0 || math_depth > 0 || ppr_depth > 0 {
                        continue;
                    }
                    match e.name().as_ref() {
                        b"w:fldChar" => {
                            if let Some(ft) = read_attr(e, b"w:fldCharType") {
                                if ft == "begin" {
                                    fld_depth += 1;
                                    run_protected = true;
                                } else if ft == "end" {
                                    fld_depth = fld_depth.saturating_sub(1);
                                    run_protected = true;
                                }
                            }
                        }
                        b"w:vertAlign" if rpr_depth == 1 => {
                            vert_align_xml = Some(p_xml[ev_start..ev_end].to_string());
                        }
                        b"w:rPr" if in_run && !run_protected && rpr_depth == 0 => {
                            run_rpr_target = Some((
                                ByteSpan {
                                    start: p_base + ev_start,
                                    end: p_base + ev_end,
                                },
                                None,
                            ));
                        }
                        b"w:footnoteReference"
                        | b"w:endnoteReference"
                        | b"w:commentReference"
                        | b"w:drawing"
                        | b"w:pict"
                            if in_run =>
                        {
                            run_protected = true;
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
                    if matches!(qn.as_ref(), b"m:oMath" | b"m:oMathPara") {
                        math_depth = math_depth.saturating_sub(1);
                        continue;
                    }
                    if math_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == b"w:pPr" && ppr_depth > 0 {
                        ppr_depth -= 1;
                        continue;
                    }
                    if ppr_depth > 0 {
                        continue;
                    }

                    if rpr_depth > 0 {
                        if rpr_depth == 1 && qn.as_ref() == b"w:rPr" {
                            run_rpr_target = Some((
                                ByteSpan {
                                    start: rpr_start,
                                    end: p_base + ev_end,
                                },
                                vert_align_xml.take(),
                            ));
                        }
                        rpr_depth -= 1;
                    } else if qn.as_ref() == b"w:r" && in_run {
                        in_run = false;
                        if !run_protected {
                            if let Some((sp, va)) = run_rpr_target.take() {
                                match va {
                                    Some(v) => patches.replace(sp, format!("<w:rPr>{v}</w:rPr>")),
                                    None => patches.delete(sp),
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if patches.is_empty() {
        return Ok(doc_xml.to_string());
    }
    Ok(patches.apply(doc_xml)?)
}

/// Inserts a Word `TOC`, `TOF` (List of Figures), or `LOT` (List of Tables) complex
/// field (`w:dirty="true"`) after `after_para`, with an optional heading/title paragraph.
pub fn insert_toc_field(
    doc_xml: &str,
    after_para: &ParaSelector,
    kind: TocKind,
    title: Option<&str>,
) -> Result<String, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let para = resolve_paragraph(&index, after_para)?;
    if para.in_textbox || para.in_table {
        return Err(ReviewError::Edit(format!(
            "cannot insert TOC/TOF/LOT field inside table or textbox paragraph p{}",
            para.index
        )));
    }

    let mut insert_xml = String::new();
    if let Some(t) = title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            insert_xml.push_str(&format!(
                r#"<w:p><w:r><w:rPr><w:b/><w:bCs/></w:rPr><w:t>{}</w:t></w:r></w:p>"#,
                escape_xml_text(trimmed)
            ));
        }
    }

    let instr = escape_xml_text(kind.field_instruction());
    insert_xml.push_str(&format!(
        concat!(
            r#"<w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>Update fields in Microsoft Word to populate.</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p>"#,
        ),
        instr
    ));

    let mut patches = PatchSet::new();
    patches.insert_at(para.span.end, insert_xml);
    Ok(patches.apply(doc_xml)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_cite::validate_citations;

    const SAMPLE_STYLES: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="a"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="a"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
        r#"</w:styles>"#,
    );

    #[test]
    fn lists_and_resolves_styles_with_cn_en_aliases() {
        let styles = list_styles(SAMPLE_STYLES).unwrap();
        assert_eq!(styles.len(), 3);
        assert!(styles[0].is_default);
        assert_eq!(styles[1].based_on.as_deref(), Some("a"));

        assert_eq!(resolve_style_id(SAMPLE_STYLES, "正文").as_deref(), Some("a"));
        assert_eq!(
            resolve_style_id(SAMPLE_STYLES, "Normal").as_deref(),
            Some("a")
        );
        assert_eq!(
            resolve_style_id(SAMPLE_STYLES, "标题 1").as_deref(),
            Some("Heading1")
        );
        assert_eq!(
            resolve_style_id(SAMPLE_STYLES, "Heading 1").as_deref(),
            Some("Heading1")
        );
        assert_eq!(
            resolve_style_id(SAMPLE_STYLES, "题注").as_deref(),
            Some("Caption")
        );
        assert_eq!(resolve_style_id(SAMPLE_STYLES, "NonExistent"), None);
    }

    #[test]
    fn creates_and_updates_named_style() {
        let spec = StyleSpec {
            style_id: "NatureHeading".to_string(),
            style_type: "paragraph".to_string(),
            name: Some("Nature Heading".to_string()),
            based_on: Some("Heading1".to_string()),
            font: Some("Arial".to_string()),
            size_pt: Some(11.0),
            bold: Some(true),
            color: Some("1F4E79".to_string()),
            ..Default::default()
        };
        let created = create_or_update_style(SAMPLE_STYLES, &spec).unwrap();
        assert!(created.contains(r#"w:styleId="NatureHeading""#));
        assert!(created.contains(r#"<w:sz w:val="22"/>"#));
        assert!(created.contains(r#"<w:color w:val="1F4E79"/>"#));

        let mut updated_spec = spec;
        updated_spec.color = Some("000000".to_string());
        let updated = create_or_update_style(&created, &updated_spec).unwrap();
        assert!(updated.contains(r#"<w:color w:val="000000"/>"#));
        assert!(!updated.contains("1F4E79"));
    }

    #[test]
    fn applies_style_clears_direct_formatting_safely_and_inserts_toc() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:b/><w:color w:val="FF0000"/></w:rPr><w:t>Title</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:i/><w:sz w:val="28"/></w:rPr><w:t>Body</w:t></w:r><w:r><w:rPr><w:b/><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Cambria Math"/></w:rPr><m:t>x</m:t></m:r></m:oMath><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let d1 = apply_paragraph_style(doc, 0, 1, "Heading1").unwrap();
        assert!(d1.contains(r#"<w:pPr><w:pStyle w:val="Heading1"/></w:pPr>"#));

        let d2 = clear_direct_formatting(&d1, 0, 2).unwrap();
        assert!(!d2.contains("FF0000"));
        assert!(!d2.contains(r#"<w:sz w:val="28"/>"#));
        // Preserves superscript vertAlign and Cambria Math inside oMath and citation fields.
        assert!(d2.contains(r#"<w:rPr><w:vertAlign w:val="superscript"/></w:rPr>"#));
        assert!(d2.contains(r#"<w:rFonts w:ascii="Cambria Math"/>"#));
        let idx2 = DocumentIndex::parse(&d2).unwrap();
        assert!(validate_citations(&d2, &idx2).is_ok());

        let d3 = insert_toc_field(&d2, &ParaSelector::Index(0), TocKind::Toc, Some("Contents")).unwrap();
        let d4 = insert_toc_field(&d3, &ParaSelector::Index(0), TocKind::Tof, None).unwrap();
        let d5 = insert_toc_field(&d4, &ParaSelector::Index(0), TocKind::Lot, None).unwrap();
        assert!(d5.contains(r#"TOC \o "1-3" \h \z \u"#));
        assert!(d5.contains(r#"TOC \h \z \c "Figure""#));
        assert!(d5.contains(r#"TOC \h \z \c "Table""#));
        assert!(d5.contains(r#"w:dirty="true""#));
    }
}
