use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_omml::{compile_latex_to_omml, lint_omml};
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, PatchSet, RunBuilder, RunStyle, TableRowSpan,
    extract_editable_clusters_with_context, extract_para_style_template, parse_table_structure,
    verify_well_formed_xml,
};

use crate::track::{build_run_with_rpr_xml, emit_cluster_slice};
use crate::{ReviewError, TrackChangeBuilder};

/// JSON-compatible value tree for template substitution via [`fill_templates_in_parts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TemplateValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    String(String),
    Array(Vec<TemplateValue>),
    Object(BTreeMap<String, TemplateValue>),
}

impl TemplateValue {
    pub fn as_object(&self) -> Option<&BTreeMap<String, TemplateValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<TemplateValue>> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }
}

/// Kind of template placeholder discovered by [`inspect_templates_in_parts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateVarKind {
    Scalar,
    Array,
    SectionEnd,
}

/// A single occurrence of a `{{key}}` placeholder inside an OOXML part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateOccurrence {
    pub part: String,
    pub para_idx: usize,
    pub in_table: bool,
    pub in_textbox: bool,
    pub raw_tag: String,
    pub snippet: String,
}

/// Aggregated metadata for one template variable across all scanned parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateVarInfo {
    pub name: String,
    pub kind: TemplateVarKind,
    pub count: usize,
    pub parts: Vec<String>,
    pub occurrences: Vec<TemplateOccurrence>,
}

/// Syntax or structural warning detected during template scanning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateWarning {
    pub part: String,
    pub para_idx: usize,
    pub kind: String,
    pub message: String,
    pub snippet: String,
}

/// Summary of placeholders and syntax warnings across package XML parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateInspectReport {
    pub total_placeholders: usize,
    pub variables: Vec<TemplateVarInfo>,
    pub warnings: Vec<TemplateWarning>,
    pub parts_scanned: Vec<String>,
}

/// Options controlling template substitution via [`fill_templates_in_parts`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateFillOptions {
    pub strict: bool,
    pub rich: bool,
    pub track_changes: bool,
    pub author: String,
    pub date_iso: Option<String>,
    pub include_sdt: bool,
}

impl Default for TemplateFillOptions {
    fn default() -> Self {
        Self {
            strict: false,
            rich: false,
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
            include_sdt: false,
        }
    }
}

impl TemplateFillOptions {
    fn resolved_date(&self) -> String {
        self.date_iso
            .clone()
            .unwrap_or_else(crate::time_util::utc_now_iso8601)
    }
}

/// Summary returned after filling template placeholders across package parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateFillReport {
    pub parts_modified: Vec<String>,
    pub placeholders_replaced: usize,
    pub rows_cloned: usize,
    pub rows_removed: usize,
    pub missing_keys: Vec<String>,
    pub warnings: Vec<TemplateWarning>,
    pub track_changes: bool,
}

#[derive(Debug, Clone)]
struct RawToken {
    m_start: usize,
    m_end: usize,
    kind: TemplateVarKind,
    name: String,
    raw_tag: String,
}

#[derive(Debug, Clone)]
struct RawWarn {
    kind: &'static str,
    message: String,
    snippet: String,
}

fn scan_cluster_tokens(text: &str) -> (Vec<RawToken>, Vec<RawWarn>) {
    let mut tokens = Vec::new();
    let mut warns = Vec::new();
    let mut cursor = 0usize;

    while cursor < text.len() {
        let rest = &text[cursor..];
        let next_open = rest.find("{{");
        let next_close = rest.find("}}");

        match (next_open, next_close) {
            (None, None) => break,
            (None, Some(rel_close)) => {
                let abs = cursor + rel_close;
                warns.push(RawWarn {
                    kind: "stray_close_brace",
                    message: "stray closing '}}' without matching '{{'".to_string(),
                    snippet: snippet_around(text, abs, abs + 2),
                });
                cursor = abs + 2;
            }
            (Some(rel_open), Some(rel_close)) if rel_close < rel_open => {
                let abs = cursor + rel_close;
                warns.push(RawWarn {
                    kind: "stray_close_brace",
                    message: "stray closing '}}' without matching '{{'".to_string(),
                    snippet: snippet_around(text, abs, abs + 2),
                });
                cursor = abs + 2;
            }
            (Some(rel_open), _) => {
                let open = cursor + rel_open;
                let after = &text[open + 2..];
                let Some(close_rel) = after.find("}}") else {
                    warns.push(RawWarn {
                        kind: "unclosed_open_brace",
                        message: "unclosed '{{' placeholder without matching '}}'".to_string(),
                        snippet: snippet_around(text, open, text.len()),
                    });
                    break;
                };
                if let Some(inner_open_rel) = after.find("{{") {
                    if inner_open_rel < close_rel {
                        warns.push(RawWarn {
                            kind: "unclosed_open_brace",
                            message: "nested or unclosed '{{' before matching '}}'".to_string(),
                            snippet: snippet_around(text, open, open + 2 + inner_open_rel),
                        });
                        cursor = open + 2 + inner_open_rel;
                        continue;
                    }
                }
                let close = open + 2 + close_rel;
                let raw_tag = text[open..close + 2].to_string();
                let inner = text[open + 2..close].trim();
                if inner.is_empty() {
                    warns.push(RawWarn {
                        kind: "empty_placeholder",
                        message: "empty '{{}}' template placeholder".to_string(),
                        snippet: snippet_around(text, open, close + 2),
                    });
                } else if let Some(rest_name) = inner.strip_prefix('#') {
                    let name = rest_name.trim();
                    if name.is_empty() {
                        warns.push(RawWarn {
                            kind: "empty_placeholder",
                            message: "empty '{{#}}' section tag".to_string(),
                            snippet: snippet_around(text, open, close + 2),
                        });
                    } else {
                        tokens.push(RawToken {
                            m_start: open,
                            m_end: close + 2,
                            kind: TemplateVarKind::Array,
                            name: name.to_string(),
                            raw_tag,
                        });
                    }
                } else if let Some(rest_name) = inner.strip_prefix('/') {
                    let name = rest_name.trim();
                    if name.is_empty() {
                        warns.push(RawWarn {
                            kind: "empty_placeholder",
                            message: "empty '{{/}}' closing section tag".to_string(),
                            snippet: snippet_around(text, open, close + 2),
                        });
                    } else {
                        tokens.push(RawToken {
                            m_start: open,
                            m_end: close + 2,
                            kind: TemplateVarKind::SectionEnd,
                            name: name.to_string(),
                            raw_tag,
                        });
                    }
                } else {
                    tokens.push(RawToken {
                        m_start: open,
                        m_end: close + 2,
                        kind: TemplateVarKind::Scalar,
                        name: inner.to_string(),
                        raw_tag,
                    });
                }
                cursor = close + 2;
            }
        }
    }

    (tokens, warns)
}

fn snippet_around(text: &str, start: usize, end: usize) -> String {
    let mut lo = start.saturating_sub(20);
    while lo > 0 && !text.is_char_boundary(lo) {
        lo -= 1;
    }
    let mut hi = (end + 20).min(text.len());
    while hi < text.len() && !text.is_char_boundary(hi) {
        hi += 1;
    }
    text[lo..hi].chars().take(100).collect()
}

/// Scans `parts` (`(part_name, xml)`) for `{{key}}` and `{{#section}}...{{/section}}`
/// placeholders across paragraphs, tables, headers/footers, footnotes, and textboxes,
/// including placeholders split across multiple `<w:r>` runs or `<w:proofErr/>` markers.
pub fn inspect_templates_in_parts(
    parts: &[(&str, &str)],
) -> Result<TemplateInspectReport, ReviewError> {
    inspect_templates_in_parts_with_opts(parts, false)
}

/// Variant of [`inspect_templates_in_parts`] allowing optional inclusion of non-citation `<w:sdt>` runs.
pub fn inspect_templates_in_parts_with_opts(
    parts: &[(&str, &str)],
    include_sdt: bool,
) -> Result<TemplateInspectReport, ReviewError> {
    struct VarAccum {
        kind: TemplateVarKind,
        count: usize,
        parts: BTreeSet<String>,
        occurrences: Vec<TemplateOccurrence>,
    }

    let mut report = TemplateInspectReport::default();
    let mut vars: BTreeMap<String, VarAccum> = BTreeMap::new();

    for &(part_name, xml) in parts {
        report.parts_scanned.push(part_name.to_string());
        let index = DocumentIndex::parse(xml)?;
        let mut open_sections: Vec<(String, usize, String)> = Vec::new();

        for p in &index.paragraphs {
            let clusters = extract_editable_clusters_with_context(
                xml,
                p.span,
                include_sdt,
                index.incoming_complex_fields(p.span.start),
            )?;
            for cluster in &clusters {
                let (tokens, warns) = scan_cluster_tokens(&cluster.combined_text);
                for w in warns {
                    report.warnings.push(TemplateWarning {
                        part: part_name.to_string(),
                        para_idx: p.index,
                        kind: w.kind.to_string(),
                        message: w.message,
                        snippet: w.snippet,
                    });
                }

                for tok in tokens {
                    match tok.kind {
                        TemplateVarKind::Array => {
                            open_sections.push((
                                tok.name.clone(),
                                p.index,
                                snippet_around(&cluster.combined_text, tok.m_start, tok.m_end),
                            ));
                            report.total_placeholders += 1;
                            let entry = vars.entry(tok.name).or_insert_with(|| VarAccum {
                                kind: TemplateVarKind::Array,
                                count: 0,
                                parts: BTreeSet::new(),
                                occurrences: Vec::new(),
                            });
                            entry.kind = TemplateVarKind::Array;
                            entry.count += 1;
                            entry.parts.insert(part_name.to_string());
                            entry.occurrences.push(TemplateOccurrence {
                                part: part_name.to_string(),
                                para_idx: p.index,
                                in_table: p.in_table,
                                in_textbox: p.in_textbox,
                                raw_tag: tok.raw_tag,
                                snippet: cluster.combined_text.chars().take(100).collect(),
                            });
                        }
                        TemplateVarKind::SectionEnd => {
                            if let Some(pos) = open_sections
                                .iter()
                                .rposition(|(open_name, _, _)| open_name == &tok.name)
                            {
                                open_sections.remove(pos);
                            } else {
                                report.warnings.push(TemplateWarning {
                                    part: part_name.to_string(),
                                    para_idx: p.index,
                                    kind: "unmatched_section".to_string(),
                                    message: format!(
                                        "closing section '{{{{/{}}}}}' without matching '{{{{#{}}}}}'",
                                        tok.name, tok.name
                                    ),
                                    snippet: snippet_around(
                                        &cluster.combined_text,
                                        tok.m_start,
                                        tok.m_end,
                                    ),
                                });
                            }
                        }
                        TemplateVarKind::Scalar => {
                            report.total_placeholders += 1;
                            let entry = vars.entry(tok.name).or_insert_with(|| VarAccum {
                                kind: TemplateVarKind::Scalar,
                                count: 0,
                                parts: BTreeSet::new(),
                                occurrences: Vec::new(),
                            });
                            entry.count += 1;
                            entry.parts.insert(part_name.to_string());
                            entry.occurrences.push(TemplateOccurrence {
                                part: part_name.to_string(),
                                para_idx: p.index,
                                in_table: p.in_table,
                                in_textbox: p.in_textbox,
                                raw_tag: tok.raw_tag,
                                snippet: cluster.combined_text.chars().take(100).collect(),
                            });
                        }
                    }
                }
            }
        }

        for (name, para_idx, snippet) in open_sections {
            report.warnings.push(TemplateWarning {
                part: part_name.to_string(),
                para_idx,
                kind: "unmatched_section".to_string(),
                message: format!(
                    "opening section '{{{{#{name}}}}}' without matching '{{{{/{name}}}}}'"
                ),
                snippet,
            });
        }
    }

    report.variables = vars
        .into_iter()
        .map(|(name, acc)| TemplateVarInfo {
            name,
            kind: acc.kind,
            count: acc.count,
            parts: acc.parts.into_iter().collect(),
            occurrences: acc.occurrences,
        })
        .collect();

    Ok(report)
}

#[derive(Debug, Clone)]
enum RichPiece {
    Text {
        text: String,
        bold: bool,
        italic: bool,
        vert_align: Option<&'static str>,
    },
    Math {
        latex: String,
        display: bool,
    },
}

fn find_closing_unescaped(slice: &[char], delim: char) -> Option<usize> {
    let mut i = 0;
    while i < slice.len() {
        if slice[i] == '\\' && i + 1 < slice.len() {
            i += 2;
            continue;
        }
        if slice[i] == delim {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_closing_double(slice: &[char], delim: char) -> Option<usize> {
    let mut i = 0;
    while i + 1 < slice.len() {
        if slice[i] == '\\' && i + 1 < slice.len() {
            i += 2;
            continue;
        }
        if slice[i] == delim && slice[i + 1] == delim {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_template_rich_markup(input: &str) -> Vec<RichPiece> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    let flush_plain = |plain: &mut String, pieces: &mut Vec<RichPiece>| {
        if !plain.is_empty() {
            pieces.push(RichPiece::Text {
                text: std::mem::take(plain),
                bold: false,
                italic: false,
                vert_align: None,
            });
        }
    };

    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && matches!(chars[i + 1], '$' | '*' | '^' | '~' | '\\')
        {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '$' {
            if let Some(end_rel) = find_closing_double(&chars[i + 2..], '$') {
                flush_plain(&mut plain, &mut pieces);
                let latex: String = chars[i + 2..i + 2 + end_rel].iter().collect();
                pieces.push(RichPiece::Math {
                    latex,
                    display: true,
                });
                i = i + 2 + end_rel + 2;
                continue;
            }
        }
        if c == '$' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '$') {
                flush_plain(&mut plain, &mut pieces);
                let latex: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                pieces.push(RichPiece::Math {
                    latex,
                    display: false,
                });
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if let Some(end_rel) = find_closing_double(&chars[i + 2..], '*') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 2..i + 2 + end_rel].iter().collect();
                pieces.push(RichPiece::Text {
                    text: inner,
                    bold: true,
                    italic: false,
                    vert_align: None,
                });
                i = i + 2 + end_rel + 2;
                continue;
            }
        }
        if c == '*' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '*') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                pieces.push(RichPiece::Text {
                    text: inner,
                    bold: false,
                    italic: true,
                    vert_align: None,
                });
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        if c == '^' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '^') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                pieces.push(RichPiece::Text {
                    text: inner,
                    bold: false,
                    italic: false,
                    vert_align: Some("superscript"),
                });
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        if c == '~' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '~') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                pieces.push(RichPiece::Text {
                    text: inner,
                    bold: false,
                    italic: false,
                    vert_align: Some("subscript"),
                });
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        plain.push(c);
        i += 1;
    }

    flush_plain(&mut plain, &mut pieces);
    pieces
}

fn rpr_child_order(name: &str) -> usize {
    const ORDER: &[&str] = &[
        "w:rStyle",
        "w:rFonts",
        "w:b",
        "w:bCs",
        "w:i",
        "w:iCs",
        "w:caps",
        "w:smallCaps",
        "w:strike",
        "w:dstrike",
        "w:outline",
        "w:shadow",
        "w:emboss",
        "w:imprint",
        "w:noProof",
        "w:snapToGrid",
        "w:vanish",
        "w:webHidden",
        "w:color",
        "w:spacing",
        "w:w",
        "w:kern",
        "w:position",
        "w:sz",
        "w:szCs",
        "w:highlight",
        "w:u",
        "w:effect",
        "w:bdr",
        "w:shd",
        "w:fitText",
        "w:vertAlign",
        "w:rtl",
        "w:cs",
        "w:em",
        "w:lang",
        "w:eastAsianLayout",
        "w:specVanish",
        "w:oMath",
    ];
    if name == "w:rPrChange" {
        return ORDER.len() + 1;
    }
    ORDER.iter().position(|&t| t == name).unwrap_or(ORDER.len())
}

fn scan_rpr_direct_children(
    rpr_xml: &str,
) -> Option<(bool, usize, usize, Vec<(String, ByteSpan)>)> {
    let mut reader = Reader::from_str(rpr_xml);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut root_seen = false;
    let mut root_close_start = rpr_xml.len();
    let mut children: Vec<(String, ByteSpan)> = Vec::new();
    let mut open_child: Option<(String, usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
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
                depth += 1;
                if !root_seen {
                    if depth == 1 && qn.as_ref() == "w:rPr" {
                        root_seen = true;
                    }
                    continue;
                }
                if depth == 2 && open_child.is_none() {
                    open_child = Some((qn.as_ref().to_string(), ev_start, depth));
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                if !root_seen {
                    if depth == 0 && qn.as_ref() == "w:rPr" {
                        return Some((true, ev_end.saturating_sub(2), ev_end, Vec::new()));
                    }
                    continue;
                }
                if depth == 1 && open_child.is_none() {
                    children.push((
                        qn.as_ref().to_string(),
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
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
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                if let Some((ref name, _, d)) = open_child
                    && d == closing_depth
                    && name == qn.as_ref()
                    && let Some((name, start, _)) = open_child.take()
                {
                    children.push((name, ByteSpan { start, end: ev_end }));
                } else if root_seen && closing_depth == 1 && qn.as_ref() == "w:rPr" {
                    root_close_start = ev_start;
                    break;
                }
            }
            _ => {}
        }
    }

    root_seen.then_some((false, root_close_start, rpr_xml.len(), children))
}

fn rpr_child_w_val(child_xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(child_xml);
    reader.config_mut().trim_text(false);
    if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event() {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref() == "w:val" {
                return wordx_span::decode_attr_value(&attr)
                    .ok()
                    .map(|v| v.into_owned())
                    .or_else(|| Some(attr.value.to_string()));
            }
        }
    }
    None
}

fn queue_on_off_rpr_edit(
    out: &str,
    children: &[(String, ByteSpan)],
    tag: &str,
    insert_offset: usize,
    ord: usize,
    edits: &mut Vec<(usize, usize, usize, String)>,
) {
    if let Some((_, sp)) = children.iter().find(|(n, _)| n == tag) {
        if rpr_child_w_val(&out[sp.start..sp.end])
            .is_some_and(|v| crate::is_bytes_disabled_on_off(v.as_bytes()))
        {
            edits.push((sp.start, sp.end, ord, format!("<{tag}/>")));
        }
    } else {
        edits.push((insert_offset, insert_offset, ord, format!("<{tag}/>")));
    }
}

fn merge_rpr_with_inline(
    base_rpr: Option<&str>,
    default_style: &RunStyle,
    bold: bool,
    italic: bool,
    vert_align: Option<&'static str>,
) -> String {
    if !bold && !italic && vert_align.is_none() {
        return match base_rpr {
            Some(raw) => raw.to_string(),
            None => String::new(),
        };
    }

    let Some(raw) = base_rpr else {
        let built = RunBuilder::from_style("", default_style)
            .bold(bold)
            .italic(italic)
            .superscript(vert_align == Some("superscript"))
            .build_xml();
        if let (Some(rpr_start), Some(rpr_end)) = (built.find("<w:rPr>"), built.find("</w:rPr>")) {
            let mut inner = built[rpr_start..rpr_end + "</w:rPr>".len()].to_string();
            if vert_align == Some("subscript") && !inner.contains("<w:vertAlign") {
                inner =
                    inner.replacen("</w:rPr>", r#"<w:vertAlign w:val="subscript"/></w:rPr>"#, 1);
            }
            return inner;
        }
        return String::new();
    };

    let Some((root_is_empty, raw_close_start, raw_empty_end, children)) =
        scan_rpr_direct_children(raw)
    else {
        return raw.to_string();
    };

    let (mut out, close_start) =
        if root_is_empty && raw.as_bytes().get(raw_close_start..raw_empty_end) == Some(b"/>") {
            let mut expanded = String::with_capacity(raw.len() + 8);
            expanded.push_str(&raw[..raw_close_start]);
            expanded.push_str("></w:rPr>");
            let cs = raw_close_start + 1;
            expanded.push_str(&raw[raw_empty_end..]);
            (expanded, cs)
        } else {
            (raw.to_string(), raw_close_start)
        };

    let insert_pos = |rank: usize| {
        children
            .iter()
            .filter(|(n, _)| rpr_child_order(n) > rank)
            .map(|(_, sp)| sp.start)
            .min()
            .unwrap_or(close_start)
    };

    let mut edits: Vec<(usize, usize, usize, String)> = Vec::new();
    if bold {
        let pos_b = insert_pos(rpr_child_order("w:b"));
        queue_on_off_rpr_edit(&out, &children, "w:b", pos_b, 0, &mut edits);
        let pos_bcs = if children.iter().any(|(n, _)| n == "w:b") {
            insert_pos(rpr_child_order("w:bCs"))
        } else {
            pos_b
        };
        queue_on_off_rpr_edit(&out, &children, "w:bCs", pos_bcs, 1, &mut edits);
    }
    if italic {
        let pos_i = insert_pos(rpr_child_order("w:i"));
        queue_on_off_rpr_edit(&out, &children, "w:i", pos_i, 2, &mut edits);
        let pos_ics = if children.iter().any(|(n, _)| n == "w:i") {
            insert_pos(rpr_child_order("w:iCs"))
        } else {
            pos_i
        };
        queue_on_off_rpr_edit(&out, &children, "w:iCs", pos_ics, 3, &mut edits);
    }
    if let Some(va) = vert_align {
        if let Some((_, sp)) = children.iter().find(|(n, _)| n == "w:vertAlign") {
            if rpr_child_w_val(&out[sp.start..sp.end]).as_deref() != Some(va) {
                edits.push((
                    sp.start,
                    sp.end,
                    4,
                    format!(r#"<w:vertAlign w:val="{va}"/>"#),
                ));
            }
        } else {
            edits.push((
                insert_pos(rpr_child_order("w:vertAlign")),
                insert_pos(rpr_child_order("w:vertAlign")),
                4,
                format!(r#"<w:vertAlign w:val="{va}"/>"#),
            ));
        }
    }

    edits.sort_by_key(|(start, end, ord, _)| {
        (
            std::cmp::Reverse(*start),
            std::cmp::Reverse(*end),
            std::cmp::Reverse(*ord),
        )
    });
    for (start, end, _, frag) in edits {
        out.replace_range(start..end, &frag);
    }
    out
}

fn compile_template_replacement_xml(
    value: &str,
    base_rpr: Option<&str>,
    default_style: &RunStyle,
    rich: bool,
    mut tb: Option<&mut TrackChangeBuilder>,
) -> Result<String, ReviewError> {
    if !rich {
        if value.is_empty() {
            return Ok(String::new());
        }
        let run_xml = build_run_with_rpr_xml(base_rpr, value, false);
        return match tb {
            Some(tb_ref) => tb_ref.wrap_insertion(&run_xml),
            None => Ok(run_xml),
        };
    }

    let pieces = parse_template_rich_markup(value);
    let mut out = String::new();
    let mut buffered_runs = String::new();

    let flush_runs = |buf: &mut String,
                      out: &mut String,
                      tb: &mut Option<&mut TrackChangeBuilder>|
     -> Result<(), ReviewError> {
        if buf.is_empty() {
            return Ok(());
        }
        match tb.as_deref_mut() {
            Some(tb_ref) => out.push_str(&tb_ref.wrap_insertion(buf)?),
            None => out.push_str(buf),
        }
        buf.clear();
        Ok(())
    };

    for piece in pieces {
        match piece {
            RichPiece::Text {
                text,
                bold,
                italic,
                vert_align,
            } => {
                if text.is_empty() {
                    continue;
                }
                let merged_rpr =
                    merge_rpr_with_inline(base_rpr, default_style, bold, italic, vert_align);
                let rpr_opt = if merged_rpr.is_empty() {
                    None
                } else {
                    Some(merged_rpr.as_str())
                };
                buffered_runs.push_str(&build_run_with_rpr_xml(rpr_opt, &text, false));
            }
            RichPiece::Math { latex, display } => {
                flush_runs(&mut buffered_runs, &mut out, &mut tb)?;
                let omml = compile_latex_to_omml(&latex, display).map_err(|e| {
                    ReviewError::Edit(format!("invalid template math '{latex}': {e}"))
                })?;
                let issues = lint_omml(&omml);
                if !issues.is_empty() {
                    return Err(ReviewError::Edit(format!(
                        "template math '{latex}' failed OMML lint: {}",
                        issues[0].message
                    )));
                }
                out.push_str(&omml);
            }
        }
    }

    flush_runs(&mut buffered_runs, &mut out, &mut tb)?;
    Ok(out)
}

fn cluster_run_offsets(cluster: &EditableCluster) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(cluster.runs.len());
    let mut acc = 0usize;
    for r in &cluster.runs {
        let next = acc + r.text.len();
        out.push((acc, next));
        acc = next;
    }
    out
}

fn first_matching_rpr<'a>(
    cluster: &'a EditableCluster,
    run_offsets: &[(usize, usize)],
    m_start: usize,
    m_end: usize,
) -> Option<&'a str> {
    let first_idx = run_offsets
        .iter()
        .position(|(s, e)| *e > m_start && *s < m_end)?;
    let last_idx = run_offsets
        .iter()
        .rposition(|(s, e)| *e > m_start && *s < m_end)?;
    cluster.runs[first_idx]
        .rpr_xml
        .as_deref()
        .or_else(|| (first_idx..=last_idx).find_map(|i| cluster.runs[i].rpr_xml.as_deref()))
}

fn resolve_data_key<'a>(data: &'a TemplateValue, key: &str) -> Option<&'a TemplateValue> {
    if let Some(obj) = data.as_object() {
        if let Some(v) = obj.get(key) {
            return Some(v);
        }
    }
    if matches!(key, "." | "this") && !data.is_object() && !data.is_array() {
        return Some(data);
    }
    let mut cur = data;
    for part in key.split('.') {
        match cur {
            TemplateValue::Object(map) => {
                cur = map.get(part)?;
            }
            TemplateValue::Array(arr) => {
                let idx: usize = part.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn format_scalar_value(v: &TemplateValue) -> Option<String> {
    match v {
        TemplateValue::String(s) => Some(s.clone()),
        TemplateValue::Int(n) => Some(n.to_string()),
        TemplateValue::UInt(n) => Some(n.to_string()),
        TemplateValue::Float(n) => Some(n.to_string()),
        TemplateValue::Bool(b) => Some(b.to_string()),
        TemplateValue::Null => Some(String::new()),
        TemplateValue::Array(_) | TemplateValue::Object(_) => None,
    }
}

struct ReplacedSegment {
    m_start: usize,
    m_end: usize,
    replacement_text: String,
    rich: bool,
}

#[allow(clippy::too_many_arguments)]
fn patch_cluster_segments(
    cluster: &EditableCluster,
    segments: &[ReplacedSegment],
    default_style: &RunStyle,
    mut tb: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut u64,
    patches: &mut PatchSet,
) -> Result<usize, ReviewError> {
    if segments.is_empty() {
        return Ok(0);
    }

    let run_offsets = cluster_run_offsets(cluster);
    let hay_len = cluster.combined_text.len();

    if segments.len() == 1 {
        let seg = &segments[0];
        let first_idx = run_offsets
            .iter()
            .position(|(s, e)| *e > seg.m_start && *s < seg.m_end)
            .ok_or_else(|| ReviewError::Edit("internal placeholder run offset mismatch".into()))?;
        let last_idx = run_offsets
            .iter()
            .rposition(|(s, e)| *e > seg.m_start && *s < seg.m_end)
            .ok_or_else(|| ReviewError::Edit("internal placeholder run offset mismatch".into()))?;
        let first_run = &cluster.runs[first_idx];
        let last_run = &cluster.runs[last_idx];
        let prefix = &first_run.text[..(seg.m_start - run_offsets[first_idx].0)];
        let suffix = &last_run.text[(seg.m_end - run_offsets[last_idx].0)..];
        let base_rpr = first_matching_rpr(cluster, &run_offsets, seg.m_start, seg.m_end);

        let prefix_xml = if prefix.is_empty() {
            String::new()
        } else {
            build_run_with_rpr_xml(first_run.rpr_xml.as_deref(), prefix, false)
        };
        let suffix_xml = if suffix.is_empty() {
            String::new()
        } else {
            build_run_with_rpr_xml(last_run.rpr_xml.as_deref(), suffix, false)
        };

        if let Some(tb_ref) = tb.as_deref_mut() {
            let del_runs = emit_cluster_slice(cluster, &run_offsets, seg.m_start, seg.m_end, true);
            let del_xml = tb_ref.wrap_deletion(&del_runs)?;
            let ins_xml = compile_template_replacement_xml(
                &seg.replacement_text,
                base_rpr,
                default_style,
                seg.rich,
                Some(tb_ref),
            )?;

            if let Some(ins) = &cluster.ins_wrapper {
                let middle_xml = format!("{del_xml}{ins_xml}");
                let (span, out) = crate::track::wrap_split_ins_single_replacement(
                    ins,
                    first_run.run_span.start,
                    last_run.run_span.end,
                    &prefix_xml,
                    &middle_xml,
                    &suffix_xml,
                    || tb_ref.alloc_id(),
                );
                patches.replace(span, out);
                return Ok(1);
            }

            let out = format!("{prefix_xml}{del_xml}{ins_xml}{suffix_xml}");
            patches.replace(
                ByteSpan {
                    start: first_run.run_span.start,
                    end: last_run.run_span.end,
                },
                out,
            );
            return Ok(1);
        }

        let mid_xml = compile_template_replacement_xml(
            &seg.replacement_text,
            base_rpr,
            default_style,
            seg.rich,
            None,
        )?;
        if let Some(ins) = &cluster.ins_wrapper {
            if mid_xml.contains("<m:oMath") {
                let (span, out) = crate::track::wrap_split_ins_single_replacement(
                    ins,
                    first_run.run_span.start,
                    last_run.run_span.end,
                    &prefix_xml,
                    &mid_xml,
                    &suffix_xml,
                    || {
                        let id = *fallback_next_id;
                        *fallback_next_id += 1;
                        id
                    },
                );
                patches.replace(span, out);
                return Ok(1);
            }
        }

        patches.replace(
            ByteSpan {
                start: first_run.run_span.start,
                end: last_run.run_span.end,
            },
            format!("{prefix_xml}{mid_xml}{suffix_xml}"),
        );
        return Ok(1);
    }

    // Multiple placeholders inside the same cluster: rebuild contiguous span [first_run .. last_run]
    let first_seg = &segments[0];
    let Some(last_seg) = segments.last() else {
        return Ok(0);
    };
    let first_idx = run_offsets
        .iter()
        .position(|(s, e)| *e > first_seg.m_start && *s < first_seg.m_end)
        .ok_or_else(|| ReviewError::Edit("internal placeholder run offset mismatch".into()))?;
    let last_idx = run_offsets
        .iter()
        .rposition(|(s, e)| *e > last_seg.m_start && *s < last_seg.m_end)
        .ok_or_else(|| ReviewError::Edit("internal placeholder run offset mismatch".into()))?;
    let first_run = &cluster.runs[first_idx];
    let last_run = &cluster.runs[last_idx];
    let span_start_offset = run_offsets[first_idx].0;
    let span_end_offset = run_offsets[last_idx].1;

    if let Some(ins) = &cluster.ins_wrapper
        && tb.is_some()
    {
        let ranges: Vec<(usize, usize)> = segments.iter().map(|s| (s.m_start, s.m_end)).collect();
        crate::track::patch_multi_split_in_ins(
            cluster,
            &run_offsets,
            ins,
            first_idx,
            last_idx,
            &ranges,
            tb,
            fallback_next_id,
            |seg_idx, (m_start, m_end), tb_opt| {
                let tb_ref = tb_opt.ok_or_else(|| {
                    ReviewError::Edit("missing TrackChangeBuilder for split ins".into())
                })?;
                let seg = &segments[seg_idx];
                let del_inner = emit_cluster_slice(cluster, &run_offsets, m_start, m_end, true);
                let mut rep = tb_ref.wrap_deletion(&del_inner)?;
                let base_rpr = first_matching_rpr(cluster, &run_offsets, m_start, m_end);
                rep.push_str(&compile_template_replacement_xml(
                    &seg.replacement_text,
                    base_rpr,
                    default_style,
                    seg.rich,
                    Some(tb_ref),
                )?);
                Ok(rep)
            },
            patches,
        )?;
        return Ok(segments.len());
    }

    let mut rebuilt = String::new();
    let mut cursor = span_start_offset;

    for seg in segments {
        let seg_before = emit_cluster_slice(cluster, &run_offsets, cursor, seg.m_start, false);
        if !seg_before.is_empty() {
            rebuilt.push_str(&seg_before);
        }
        let base_rpr = first_matching_rpr(cluster, &run_offsets, seg.m_start, seg.m_end);
        if let Some(tb_ref) = tb.as_deref_mut() {
            let del_inner = emit_cluster_slice(cluster, &run_offsets, seg.m_start, seg.m_end, true);
            rebuilt.push_str(&tb_ref.wrap_deletion(&del_inner)?);
            rebuilt.push_str(&compile_template_replacement_xml(
                &seg.replacement_text,
                base_rpr,
                default_style,
                seg.rich,
                Some(tb_ref),
            )?);
        } else {
            rebuilt.push_str(&compile_template_replacement_xml(
                &seg.replacement_text,
                base_rpr,
                default_style,
                seg.rich,
                None,
            )?);
        }
        cursor = seg.m_end;
    }
    let tail = emit_cluster_slice(
        cluster,
        &run_offsets,
        cursor,
        span_end_offset.min(hay_len),
        false,
    );
    if !tail.is_empty() {
        rebuilt.push_str(&tail);
    }

    if let Some(ins) = &cluster.ins_wrapper {
        if rebuilt.contains("<m:oMath") {
            // If untracked rich substitution inside an existing <w:ins> injected <m:oMath>,
            // split the <w:ins> around math blocks by rebuilding across the enclosing <w:ins>.
            let at_ins_start = first_run.run_span.start == ins.ins_span.start + ins.open_tag.len();
            let at_ins_end = last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end;
            let patch_start = if at_ins_start {
                ins.ins_span.start
            } else {
                first_run.run_span.start
            };
            let patch_end = if at_ins_end {
                ins.ins_span.end
            } else {
                last_run.run_span.end
            };
            let split =
                split_ins_around_math(&rebuilt, &ins.open_tag, at_ins_start, at_ins_end, || {
                    let id = *fallback_next_id;
                    *fallback_next_id += 1;
                    id
                });
            patches.replace(
                ByteSpan {
                    start: patch_start,
                    end: patch_end,
                },
                split,
            );
            return Ok(segments.len());
        }
    }

    patches.replace(
        ByteSpan {
            start: first_run.run_span.start,
            end: last_run.run_span.end,
        },
        rebuilt,
    );
    Ok(segments.len())
}

fn split_ins_around_math(
    inner_xml: &str,
    open_tag: &str,
    at_ins_start: bool,
    at_ins_end: bool,
    mut alloc_id: impl FnMut() -> u64,
) -> String {
    let mut out = String::new();
    let mut cursor = 0usize;
    let mut in_ins = false;
    if !at_ins_start {
        // Pre-prefix runs inside the caller's existing <w:ins> were left before patch_start.
        out.push_str("</w:ins>");
    }
    while cursor < inner_xml.len() {
        let next_para_math = inner_xml[cursor..].find("<m:oMathPara");
        let next_inline_math = inner_xml[cursor..].find("<m:oMath>");
        let next_inline_ns = inner_xml[cursor..].find("<m:oMath ");
        let next_math = [next_para_math, next_inline_math, next_inline_ns]
            .into_iter()
            .flatten()
            .min()
            .map(|r| cursor + r);

        let Some(m_start) = next_math else {
            let tail = &inner_xml[cursor..];
            if !tail.is_empty() {
                if !in_ins {
                    out.push_str(&crate::track::reopen_ins_tag_with_id(open_tag, alloc_id()));
                    in_ins = true;
                }
                out.push_str(tail);
            }
            break;
        };

        let before = &inner_xml[cursor..m_start];
        if !before.is_empty() {
            if !in_ins {
                out.push_str(&crate::track::reopen_ins_tag_with_id(open_tag, alloc_id()));
                in_ins = true;
            }
            out.push_str(before);
        }
        if in_ins {
            out.push_str("</w:ins>");
            in_ins = false;
        }
        let close_tag = if inner_xml[m_start..].starts_with("<m:oMathPara") {
            "</m:oMathPara>"
        } else {
            "</m:oMath>"
        };
        if let Some(rel_end) = inner_xml[m_start..].find(close_tag) {
            let m_end = m_start + rel_end + close_tag.len();
            out.push_str(&inner_xml[m_start..m_end]);
            cursor = m_end;
        } else {
            out.push_str(&inner_xml[m_start..]);
            break;
        }
    }
    if in_ins && !at_ins_end {
        // Keep open for the existing trailing suffix inside <w:ins>.
    } else if !in_ins && !at_ins_end {
        out.push_str(&crate::track::reopen_ins_tag_with_id(open_tag, alloc_id()));
    } else if in_ins && at_ins_end {
        out.push_str("</w:ins>");
    }
    out
}

fn strip_section_tags_from_row(
    row_xml: &str,
    section_name: &str,
    include_sdt: bool,
) -> Result<String, ReviewError> {
    let idx = DocumentIndex::parse(row_xml)?;
    let mut patches = PatchSet::new();
    let mut fallback_next_id = idx.revision_stats.max_id + 1;
    for p in &idx.paragraphs {
        let tpl = extract_para_style_template(p.span.slice(row_xml));
        let clusters = extract_editable_clusters_with_context(
            row_xml,
            p.span,
            include_sdt,
            idx.incoming_complex_fields(p.span.start),
        )?;
        for cluster in &clusters {
            let (tokens, _) = scan_cluster_tokens(&cluster.combined_text);
            let segs: Vec<ReplacedSegment> = tokens
                .into_iter()
                .filter(|t| {
                    matches!(t.kind, TemplateVarKind::Array | TemplateVarKind::SectionEnd)
                        && t.name == section_name
                })
                .map(|t| ReplacedSegment {
                    m_start: t.m_start,
                    m_end: t.m_end,
                    replacement_text: String::new(),
                    rich: false,
                })
                .collect();
            if !segs.is_empty() {
                patch_cluster_segments(
                    cluster,
                    &segs,
                    &tpl.run_style,
                    None,
                    &mut fallback_next_id,
                    &mut patches,
                )?;
            }
        }
    }
    if patches.is_empty() {
        Ok(row_xml.to_string())
    } else {
        Ok(patches.apply(row_xml)?)
    }
}

fn alloc_unique_para_id(used: &mut BTreeSet<String>, seed: &mut u32) -> String {
    loop {
        if *seed == 0 || *seed > 0x7FFF_FFFF {
            *seed = 0x1000_0001;
        }
        let hex = format!("{:08X}", *seed);
        *seed = if *seed >= 0x7FFF_FFFF { 1 } else { *seed + 1 };
        if used.insert(hex.clone()) {
            return hex;
        }
    }
}

fn find_attr_value_span(tag: &str, attr_name: &str) -> Option<(usize, usize, String)> {
    let bytes = tag.as_bytes();
    let needle = format!("{attr_name}=");
    let mut search_from = 0usize;
    while let Some(rel) = tag[search_from..].find(&needle) {
        let pos = search_from + rel;
        let boundary_ok = pos > 0 && bytes[pos - 1].is_ascii_whitespace();
        if boundary_ok {
            let val_prefix = pos + needle.len();
            let after = &tag[val_prefix..];
            if let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'')
                && let Some(end_rel) = after[1..].find(q)
            {
                let val_start = val_prefix + 1;
                let val_end = val_start + end_rel;
                return Some((val_start, val_end, tag[val_start..val_end].to_string()));
            }
        }
        search_from = pos + needle.len();
    }
    None
}

fn paired_range_family(qname: &str) -> Option<&'static str> {
    match qname {
        "w:bookmarkStart" | "w:bookmarkEnd" => Some("bookmark"),
        "w:moveFromRangeStart" | "w:moveFromRangeEnd" => Some("moveFromRange"),
        "w:moveToRangeStart" | "w:moveToRangeEnd" => Some("moveToRange"),
        "w:customXmlInsRangeStart" | "w:customXmlInsRangeEnd" => Some("customXmlInsRange"),
        "w:customXmlDelRangeStart" | "w:customXmlDelRangeEnd" => Some("customXmlDelRange"),
        "w:customXmlMoveFromRangeStart" | "w:customXmlMoveFromRangeEnd" => {
            Some("customXmlMoveFromRange")
        }
        "w:customXmlMoveToRangeStart" | "w:customXmlMoveToRangeEnd" => Some("customXmlMoveToRange"),
        _ => None,
    }
}

fn is_single_revision_element(qname: &str) -> bool {
    matches!(
        qname,
        "w:ins"
            | "w:del"
            | "w:moveFrom"
            | "w:moveTo"
            | "w:rPrChange"
            | "w:pPrChange"
            | "w:sectPrChange"
            | "w:tblPrChange"
            | "w:tcPrChange"
            | "w:trPrChange"
            | "w:tblGridChange"
            | "w:cellIns"
            | "w:cellDel"
            | "w:cellMerge"
    )
}

fn collect_used_para_ids_and_max_id(xml: &str) -> (BTreeSet<String>, u64) {
    let mut used_para_ids = BTreeSet::new();
    let mut max_id = 0u64;
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e) | Event::Empty(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "w:p" || qname == "w:tr" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w14:paraId" {
                            used_para_ids.insert(attr.value.to_ascii_uppercase());
                        }
                    }
                } else if paired_range_family(qname).is_some() || is_single_revision_element(qname)
                {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:id"
                            && let Ok(n) = attr.value.trim().parse::<u64>()
                        {
                            max_id = max_id.max(n);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (used_para_ids, max_id)
}

fn mint_unique_para_ids_in_cloned_row(
    row_xml: &str,
    used_para_ids: &mut BTreeSet<String>,
    seed: &mut u32,
    alloc_id: &mut impl FnMut() -> u64,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(row_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut paired_map: BTreeMap<(&'static str, String), u64> = BTreeMap::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                let tag = &row_xml[ev_start..ev_end];
                if qname == "w:p" || qname == "w:tr" {
                    if let Some((val_start, val_end, _)) = find_attr_value_span(tag, "w14:paraId") {
                        let fresh = alloc_unique_para_id(used_para_ids, seed);
                        patches.replace(
                            ByteSpan {
                                start: ev_start + val_start,
                                end: ev_start + val_end,
                            },
                            fresh,
                        );
                    }
                } else if let Some(family) = paired_range_family(qname) {
                    if let Some((val_start, val_end, old_id)) = find_attr_value_span(tag, "w:id") {
                        let new_id = *paired_map
                            .entry((family, old_id))
                            .or_insert_with(&mut *alloc_id);
                        patches.replace(
                            ByteSpan {
                                start: ev_start + val_start,
                                end: ev_start + val_end,
                            },
                            new_id.to_string(),
                        );
                    }
                } else if is_single_revision_element(qname)
                    && let Some((val_start, val_end, _)) = find_attr_value_span(tag, "w:id")
                {
                    let new_id = alloc_id();
                    patches.replace(
                        ByteSpan {
                            start: ev_start + val_start,
                            end: ev_start + val_end,
                        },
                        new_id.to_string(),
                    );
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        Ok(row_xml.to_string())
    } else {
        Ok(patches.apply(row_xml)?)
    }
}

pub(crate) fn ensure_part_xmlns(
    xml: &str,
    attr_name: &str,
    uri: &str,
) -> Result<String, ReviewError> {
    wordx_span::ensure_part_xmlns(xml, attr_name, uri).map_err(|e| ReviewError::Xml(e.to_string()))
}

enum ArrayRowMatch {
    Section(String),
    DotPrefix(String),
}

fn detect_array_row_match(
    xml: &str,
    index: &DocumentIndex,
    row: &TableRowSpan,
    data: &TemplateValue,
    include_sdt: bool,
) -> Result<Option<ArrayRowMatch>, ReviewError> {
    let mut opened_sections: BTreeSet<String> = BTreeSet::new();
    let mut closed_sections: BTreeSet<String> = BTreeSet::new();
    let mut dot_arrays: BTreeSet<String> = BTreeSet::new();

    for cell in &row.cells {
        for &p_span in &cell.paragraph_spans {
            let clusters = extract_editable_clusters_with_context(
                xml,
                p_span,
                include_sdt,
                index.incoming_complex_fields(p_span.start),
            )?;
            for c in &clusters {
                let (tokens, _) = scan_cluster_tokens(&c.combined_text);
                for t in tokens {
                    match t.kind {
                        TemplateVarKind::Array => {
                            opened_sections.insert(t.name);
                        }
                        TemplateVarKind::SectionEnd => {
                            closed_sections.insert(t.name);
                        }
                        TemplateVarKind::Scalar => {
                            if let Some((prefix, _)) = t.name.split_once('.') {
                                if resolve_data_key(data, prefix).is_some_and(|v| v.is_array()) {
                                    dot_arrays.insert(prefix.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(sec) = opened_sections
        .iter()
        .find(|name| closed_sections.contains(*name))
    {
        return Ok(Some(ArrayRowMatch::Section(sec.clone())));
    }
    if let Some(sec) = opened_sections.into_iter().next() {
        return Ok(Some(ArrayRowMatch::Section(sec)));
    }
    if let Some(arr) = dot_arrays.into_iter().next() {
        return Ok(Some(ArrayRowMatch::DotPrefix(arr)));
    }
    Ok(None)
}

fn build_row_scoped_data(
    root: &TemplateValue,
    array_key: &str,
    item: &TemplateValue,
) -> TemplateValue {
    let mut merged = BTreeMap::new();
    if let Some(root_obj) = root.as_object() {
        for (k, v) in root_obj {
            merged.insert(k.clone(), v.clone());
        }
    }
    match item {
        TemplateValue::Object(item_map) => {
            for (k, v) in item_map {
                merged.insert(k.clone(), v.clone());
            }
            merged.insert(array_key.to_string(), item.clone());
        }
        other => {
            merged.insert(".".to_string(), other.clone());
            merged.insert("this".to_string(), other.clone());
            merged.insert("value".to_string(), other.clone());
        }
    }
    TemplateValue::Object(merged)
}

#[allow(clippy::too_many_arguments)]
fn fill_scalar_paragraphs_in_xml(
    part_name: &str,
    xml: &str,
    data: &TemplateValue,
    opts: &TemplateFillOptions,
    skip_spans: &[ByteSpan],
    mut tb: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut u64,
    patches: &mut PatchSet,
    replaced_count: &mut usize,
    missing_keys: &mut BTreeSet<String>,
    warnings: &mut Vec<TemplateWarning>,
) -> Result<(), ReviewError> {
    let idx = DocumentIndex::parse(xml)?;

    for p in &idx.paragraphs {
        if skip_spans
            .iter()
            .any(|sp| p.span.start >= sp.start && p.span.end <= sp.end)
        {
            continue;
        }
        let tpl = extract_para_style_template(p.span.slice(xml));
        let clusters = extract_editable_clusters_with_context(
            xml,
            p.span,
            opts.include_sdt,
            idx.incoming_complex_fields(p.span.start),
        )?;
        for cluster in &clusters {
            let (tokens, raw_warns) = scan_cluster_tokens(&cluster.combined_text);
            for w in raw_warns {
                warnings.push(TemplateWarning {
                    part: part_name.to_string(),
                    para_idx: p.index,
                    kind: w.kind.to_string(),
                    message: w.message,
                    snippet: w.snippet,
                });
            }

            let mut segs = Vec::new();
            for tok in tokens {
                if tok.kind != TemplateVarKind::Scalar {
                    continue;
                }
                match resolve_data_key(data, &tok.name).and_then(format_scalar_value) {
                    Some(val_str) => {
                        segs.push(ReplacedSegment {
                            m_start: tok.m_start,
                            m_end: tok.m_end,
                            replacement_text: val_str,
                            rich: opts.rich,
                        });
                    }
                    None => {
                        missing_keys.insert(tok.name);
                    }
                }
            }
            if !segs.is_empty() {
                let cnt = patch_cluster_segments(
                    cluster,
                    &segs,
                    &tpl.run_style,
                    tb.as_deref_mut(),
                    fallback_next_id,
                    patches,
                )?;
                *replaced_count += cnt;
            }
        }
    }
    Ok(())
}

fn table_in_tc_without_sibling_para(xml: &str, tbl_span: ByteSpan) -> bool {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut tc_stack: Vec<(usize, bool)> = Vec::new();
    let mut target_tc_idx: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(e) => e,
            Err(_) => return false,
        };
        if ev_start == tbl_span.start && target_tc_idx.is_none() {
            if tc_stack.is_empty() {
                return false;
            }
            target_tc_idx = Some(tc_stack.len() - 1);
        }
        match ev {
            Event::Eof => return false,
            Event::Start(ref e) => {
                depth += 1;
                match e.name().as_ref() {
                    "w:tc" => tc_stack.push((depth, false)),
                    "w:p" => {
                        if let Some((tc_d, has_p)) = tc_stack.last_mut()
                            && depth == *tc_d + 1
                        {
                            *has_p = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if e.name().as_ref() == "w:p"
                    && let Some((tc_d, has_p)) = tc_stack.last_mut()
                    && depth == *tc_d
                {
                    *has_p = true;
                }
            }
            Event::End(ref e) => {
                if e.name().as_ref() == "w:tc" {
                    if let Some(t_idx) = target_tc_idx
                        && tc_stack.len() == t_idx + 1
                        && let Some((_, has_p)) = tc_stack.pop()
                    {
                        return !has_p;
                    }
                    tc_stack.pop();
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
}

enum PlannedRowOp<'a> {
    Keep,
    Remove,
    Clone {
        arr_key: String,
        is_section: bool,
        arr_val: &'a [TemplateValue],
    },
}

#[allow(clippy::too_many_arguments)]
fn fill_fragment_recursive(
    part_name: &str,
    xml: &str,
    data: &TemplateValue,
    opts: &TemplateFillOptions,
    tb: &mut Option<TrackChangeBuilder>,
    fallback_next_id: &mut u64,
    used_para_ids: &mut BTreeSet<String>,
    para_id_seed: &mut u32,
    report: &mut TemplateFillReport,
    missing_keys: &mut BTreeSet<String>,
) -> Result<Option<String>, ReviewError> {
    let idx = DocumentIndex::parse(xml)?;
    let mut patches = PatchSet::new();
    let mut handled_spans: Vec<ByteSpan> = Vec::new();

    for tbl in &idx.tables {
        if handled_spans
            .iter()
            .any(|sp| tbl.span.start >= sp.start && tbl.span.end <= sp.end)
        {
            continue;
        }
        let rows = parse_table_structure(xml, tbl.span)?;
        let mut planned: Vec<PlannedRowOp<'_>> = Vec::with_capacity(rows.len());
        let mut removed_count = 0usize;

        for row in &rows {
            let Some(row_match) = detect_array_row_match(xml, &idx, row, data, opts.include_sdt)?
            else {
                planned.push(PlannedRowOp::Keep);
                continue;
            };
            let (arr_key, is_section) = match row_match {
                ArrayRowMatch::Section(k) => (k, true),
                ArrayRowMatch::DotPrefix(k) => (k, false),
            };
            let Some(arr_val) = resolve_data_key(data, &arr_key).and_then(TemplateValue::as_array)
            else {
                handled_spans.push(row.span);
                missing_keys.insert(arr_key);
                planned.push(PlannedRowOp::Keep);
                continue;
            };

            if arr_val.is_empty() {
                removed_count += 1;
                planned.push(PlannedRowOp::Remove);
            } else {
                planned.push(PlannedRowOp::Clone {
                    arr_key,
                    is_section,
                    arr_val,
                });
            }
        }

        if !rows.is_empty() && removed_count == rows.len() {
            if table_in_tc_without_sibling_para(xml, tbl.span) {
                patches.replace(tbl.span, "<w:p/>");
            } else {
                patches.delete(tbl.span);
            }
            handled_spans.push(tbl.span);
            report.rows_removed += removed_count;
            continue;
        }

        for (row, op) in rows.iter().zip(planned) {
            match op {
                PlannedRowOp::Keep => {}
                PlannedRowOp::Remove => {
                    handled_spans.push(row.span);
                    patches.delete(row.span);
                    report.rows_removed += 1;
                }
                PlannedRowOp::Clone {
                    arr_key,
                    is_section,
                    arr_val,
                } => {
                    handled_spans.push(row.span);
                    let base_row_xml = if is_section {
                        strip_section_tags_from_row(
                            row.span.slice(xml),
                            &arr_key,
                            opts.include_sdt,
                        )?
                    } else {
                        row.span.slice(xml).to_string()
                    };

                    let mut cloned_xml = String::new();
                    for (elem_idx, item) in arr_val.iter().enumerate() {
                        let row_src = if elem_idx > 0 {
                            let mut alloc_id = || {
                                if let Some(tb_ref) = tb.as_mut() {
                                    let id = tb_ref.alloc_id();
                                    *fallback_next_id = (*fallback_next_id).max(id + 1);
                                    id
                                } else {
                                    let id = *fallback_next_id;
                                    *fallback_next_id += 1;
                                    id
                                }
                            };
                            mint_unique_para_ids_in_cloned_row(
                                &base_row_xml,
                                used_para_ids,
                                para_id_seed,
                                &mut alloc_id,
                            )?
                        } else {
                            base_row_xml.clone()
                        };
                        let scoped = build_row_scoped_data(data, &arr_key, item);
                        let filled_row = fill_fragment_recursive(
                            part_name,
                            &row_src,
                            &scoped,
                            opts,
                            tb,
                            fallback_next_id,
                            used_para_ids,
                            para_id_seed,
                            report,
                            missing_keys,
                        )?
                        .unwrap_or(row_src);
                        cloned_xml.push_str(&filled_row);
                    }
                    patches.replace(row.span, cloned_xml);
                    report.rows_cloned += arr_val.len();
                }
            }
        }
    }

    fill_scalar_paragraphs_in_xml(
        part_name,
        xml,
        data,
        opts,
        &handled_spans,
        tb.as_mut(),
        fallback_next_id,
        &mut patches,
        &mut report.placeholders_replaced,
        missing_keys,
        &mut report.warnings,
    )?;

    if patches.is_empty() {
        Ok(None)
    } else {
        Ok(Some(patches.apply(xml)?))
    }
}

fn fill_single_part(
    part_name: &str,
    xml: &str,
    data: &TemplateValue,
    opts: &TemplateFillOptions,
    date_iso: &str,
    report: &mut TemplateFillReport,
    missing_keys: &mut BTreeSet<String>,
) -> Result<Option<String>, ReviewError> {
    let idx = DocumentIndex::parse(xml)?;
    let (mut used_para_ids, max_seen_id) = collect_used_para_ids_and_max_id(xml);
    let max_id = idx.revision_stats.max_id.max(max_seen_id);
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(&opts.author, date_iso, max_id))
    } else {
        None
    };
    let mut fallback_next_id = max_id + 1;
    let mut para_id_seed: u32 = 0x1000_0001;

    let Some(mut updated) = fill_fragment_recursive(
        part_name,
        xml,
        data,
        opts,
        &mut tb,
        &mut fallback_next_id,
        &mut used_para_ids,
        &mut para_id_seed,
        report,
        missing_keys,
    )?
    else {
        return Ok(None);
    };

    if updated.contains("<m:") {
        updated = ensure_part_xmlns(&updated, "xmlns:m", wordx_span::OMML_NS_URI)?;
    }
    verify_well_formed_xml(&updated)?;
    Ok(Some(updated))
}

/// Fills scalar and array table-row placeholders (`{{key}}`, `{{nested.key}}`,
/// `{{#items}}...{{/items}}`, `{{items.field}}`) across all supplied OOXML parts.
///
/// Returns `(modified_parts, report)` where `modified_parts` only contains parts whose XML changed.
/// Under `opts.strict`, any missing placeholder key returns `Err(ReviewError::Edit(...))`.
pub fn fill_templates_in_parts(
    parts: &[(&str, &str)],
    data: &TemplateValue,
    opts: &TemplateFillOptions,
) -> Result<(Vec<(String, String)>, TemplateFillReport), ReviewError> {
    if !data.is_object() {
        return Err(ReviewError::Edit(
            "template data JSON must be an object mapping variable names to values".to_string(),
        ));
    }

    let date_iso = opts.resolved_date();
    let mut report = TemplateFillReport {
        track_changes: opts.track_changes,
        ..TemplateFillReport::default()
    };
    let mut missing_keys = BTreeSet::new();
    let mut modified_parts = Vec::new();

    for &(part_name, xml) in parts {
        if let Some(updated) = fill_single_part(
            part_name,
            xml,
            data,
            opts,
            &date_iso,
            &mut report,
            &mut missing_keys,
        )? {
            report.parts_modified.push(part_name.to_string());
            modified_parts.push((part_name.to_string(), updated));
        }
    }

    report.missing_keys = missing_keys.into_iter().collect();
    if opts.strict && !report.missing_keys.is_empty() {
        return Err(ReviewError::Edit(format!(
            "missing template key(s): {}",
            report.missing_keys.join(", ")
        )));
    }

    Ok((modified_parts, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tv_str(s: &str) -> TemplateValue {
        TemplateValue::String(s.to_string())
    }

    fn tv_obj(pairs: Vec<(&str, TemplateValue)>) -> TemplateValue {
        let mut map = BTreeMap::new();
        for (k, v) in pairs {
            map.insert(k.to_string(), v);
        }
        TemplateValue::Object(map)
    }

    #[test]
    fn inspect_discovers_split_runs_prooferr_headers_footnotes_and_warnings() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>{{</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:t>title</w:t></w:r><w:proofErr w:type="spellEnd"/><w:r><w:t>}} by {{author}}</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Broken {{unclosed</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Stray }}</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let hdr = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:r><w:t>Header: {{journal}} — {{author}}</w:t></w:r></w:p>"#,
            r#"</w:hdr>"#
        );
        let ftr = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:r><w:t>{{#notes}}{{id}}{{/notes}}</w:t></w:r></w:p>"#,
            r#"</w:ftr>"#
        );

        let rep = inspect_templates_in_parts(&[
            ("word/document.xml", doc),
            ("word/header1.xml", hdr),
            ("word/footer1.xml", ftr),
        ])
        .unwrap();

        assert_eq!(rep.parts_scanned.len(), 3);
        let author = rep.variables.iter().find(|v| v.name == "author").unwrap();
        assert_eq!(author.count, 2);
        assert_eq!(author.parts, vec!["word/document.xml", "word/header1.xml"]);
        assert!(rep.variables.iter().any(|v| v.name == "title"));
        assert!(rep.variables.iter().any(|v| v.name == "journal"));
        assert!(
            rep.variables
                .iter()
                .any(|v| v.name == "notes" && v.kind == TemplateVarKind::Array)
        );
        assert!(rep.warnings.iter().any(|w| w.kind == "unclosed_open_brace"));
        assert!(rep.warnings.iter().any(|w| w.kind == "stray_close_brace"));
    }

    #[test]
    fn fill_coalesces_split_runs_preserving_rpr_and_handles_rich_track_math() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:rPr><w:b/><w:color w:val="C00000"/><w:sz w:val="28"/></w:rPr><w:t>Lead: {{</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:rPr><w:b/><w:color w:val="C00000"/></w:rPr><w:t>lead_author</w:t></w:r><w:r><w:t>}}.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:t>Formula: {{formula}}</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let data = tv_obj(vec![
            ("lead_author", tv_str("Dr. Lin")),
            ("formula", tv_str("**bold** and ~sub~ with $x^2 + y$")),
        ]);
        let opts = TemplateFillOptions {
            strict: true,
            rich: true,
            track_changes: true,
            author: "Editor".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            include_sdt: false,
        };

        let (modified, rep) =
            fill_templates_in_parts(&[("word/document.xml", doc)], &data, &opts).unwrap();
        assert_eq!(modified.len(), 1);
        assert_eq!(rep.placeholders_replaced, 2);
        let updated = &modified[0].1;

        assert!(updated.contains("Dr. Lin"));
        assert!(updated.contains(r#"<w:color w:val="C00000"/>"#));
        assert!(updated.contains(r#"<w:sz w:val="28"/>"#));
        assert!(!updated.contains("{{lead_author}}"));
        assert!(!updated.contains("}}."));
        assert!(updated.contains(r#"<w:vertAlign w:val="subscript"/>"#));
        assert!(updated.contains("<m:oMath>"));

        let idx = DocumentIndex::parse(updated).unwrap();
        assert!(idx.math_spans.iter().all(|m| !m.wrapped_in_revision));
        assert_eq!(idx.paragraphs[0].final_text, "Lead: Dr. Lin.");
    }

    #[test]
    fn fill_strict_rejects_missing_key_and_clones_table_rows() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
            r#"<w:body>"#,
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="2400" w:type="dxa"/></w:tcPr><w:p w14:paraId="12345678"><w:r><w:rPr><w:b/></w:rPr><w:t>{{#rows}}{{metric}}</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{val}} ({{unit}}){{/rows}}</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
            r#"<w:p><w:r><w:t>Missing: {{optional_note}}</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let partial = tv_obj(vec![
            ("unit", tv_str("hPa")),
            (
                "rows",
                TemplateValue::Array(vec![
                    tv_obj(vec![("metric", tv_str("SLP")), ("val", tv_str("1013"))]),
                    tv_obj(vec![("metric", tv_str("Z500")), ("val", tv_str("5880"))]),
                    tv_obj(vec![("metric", tv_str("U200")), ("val", tv_str("24.5"))]),
                ]),
            ),
        ]);

        let strict_opts = TemplateFillOptions {
            strict: true,
            ..TemplateFillOptions::default()
        };
        let err = fill_templates_in_parts(&[("word/document.xml", doc)], &partial, &strict_opts)
            .unwrap_err();
        assert!(err.to_string().contains("optional_note"), "{err}");

        let non_strict = TemplateFillOptions::default();
        let (modified, rep) =
            fill_templates_in_parts(&[("word/document.xml", doc)], &partial, &non_strict).unwrap();
        assert_eq!(rep.rows_cloned, 3);
        assert_eq!(rep.missing_keys, vec!["optional_note"]);

        let updated = &modified[0].1;
        let idx = DocumentIndex::parse(updated).unwrap();
        let rows = parse_table_structure(updated, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].cells[0].text, "SLP");
        assert_eq!(rows[1].cells[1].text, "1013 (hPa)");
        assert_eq!(rows[3].cells[0].text, "U200");
        assert_eq!(rows[3].cells[1].text, "24.5 (hPa)");
        // Cloned rows must preserve unique w14:paraId values (1 original + 2 freshly minted)
        assert_eq!(updated.matches(r#"w14:paraId="12345678""#).count(), 1);
        let row_para_ids: BTreeSet<String> = idx
            .paragraphs
            .iter()
            .filter_map(|p| p.para_id.clone())
            .collect();
        assert_eq!(row_para_ids.len(), 3);
    }

    #[test]
    fn fill_rich_math_injects_xmlns_m_into_document_and_header_without_math_ns() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body><w:p><w:r><w:t>{{summary}}</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#
        );
        let hdr = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:r><w:t>{{hdr_eq}}</w:t></w:r></w:p></w:hdr>"#
        );
        let data = tv_obj(vec![
            (
                "summary",
                tv_str("We find **strong scaling** following $x^2$."),
            ),
            ("hdr_eq", tv_str("Model $y = ax + b$")),
        ]);
        let opts = TemplateFillOptions {
            strict: true,
            rich: true,
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            include_sdt: false,
        };

        let (modified, rep) = fill_templates_in_parts(
            &[("word/document.xml", doc), ("word/header1.xml", hdr)],
            &data,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.placeholders_replaced, 2);
        assert_eq!(modified.len(), 2);

        for (part, xml) in &modified {
            assert!(
                xml.contains(
                    r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#
                ),
                "missing xmlns:m on {part}: {xml}"
            );
            assert!(xml.contains("<m:oMath>"), "missing <m:oMath> on {part}");
            let idx = DocumentIndex::parse(xml).unwrap();
            assert!(idx.math_spans.iter().all(|m| !m.wrapped_in_revision));
        }
    }

    #[test]
    fn tracked_multi_placeholder_inside_ins_balances_wrappers_and_allocates_unique_ids() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:ins w:id="3" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>{{a}} and {{b}}</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="4" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>{{a}}{{b}}</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>lead {{a}} mid {{b}} tail</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="6" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t xml:space="preserve">pre </w:t></w:r><w:r><w:t>{{a}} and {{b}}</w:t></w:r><w:r><w:t xml:space="preserve"> post</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let data = tv_obj(vec![("a", tv_str("Alpha")), ("b", tv_str("Beta"))]);
        let opts_tracked = TemplateFillOptions {
            strict: true,
            rich: false,
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            include_sdt: false,
        };
        let (modified, rep) =
            fill_templates_in_parts(&[("word/document.xml", doc)], &data, &opts_tracked).unwrap();
        assert_eq!(rep.placeholders_replaced, 8);
        let updated = &modified[0].1;
        let idx = crate::track::assert_clean_ins_xml(updated, "template_multi_tracked");
        assert_eq!(idx.paragraphs[0].final_text, "Alpha and Beta");
        assert_eq!(idx.paragraphs[1].final_text, "AlphaBeta");
        assert_eq!(idx.paragraphs[2].final_text, "lead Alpha mid Beta tail");
        assert_eq!(idx.paragraphs[3].final_text, "pre Alpha and Beta post");

        let doc_rich = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:ins w:id="10" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>lead {{eq1}} mid {{eq2}} tail</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="11" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>only {{eq1}} end</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let rich_data = tv_obj(vec![("eq1", tv_str("$x$")), ("eq2", tv_str("$y$"))]);
        let opts_untracked_rich = TemplateFillOptions {
            strict: true,
            rich: true,
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            include_sdt: false,
        };
        let (mod_rich, _) = fill_templates_in_parts(
            &[("word/document.xml", doc_rich)],
            &rich_data,
            &opts_untracked_rich,
        )
        .unwrap();
        let upd_rich = &mod_rich[0].1;
        let idx_rich = crate::track::assert_clean_ins_xml(upd_rich, "template_untracked_rich");
        assert!(idx_rich.math_spans.iter().all(|m| !m.wrapped_in_revision));
    }

    #[test]
    fn merge_rpr_with_inline_avoids_prefix_collisions_and_skips_rpr_change() {
        let style = RunStyle::default();

        // <w:bdr> and <w:bCs> must not block <w:b/>; <w:bCs/> is not duplicated.
        let with_bdr = r#"<w:rPr><w:bdr w:val="single" w:sz="4"/></w:rPr>"#;
        assert_eq!(
            merge_rpr_with_inline(Some(with_bdr), &style, true, false, None),
            r#"<w:rPr><w:b/><w:bCs/><w:bdr w:val="single" w:sz="4"/></w:rPr>"#
        );

        let with_bcs = r#"<w:rPr><w:bCs/></w:rPr>"#;
        assert_eq!(
            merge_rpr_with_inline(Some(with_bcs), &style, true, false, None),
            r#"<w:rPr><w:b/><w:bCs/></w:rPr>"#
        );

        // <w:iCs> and <w:imprint> must not collide with <w:i/> placement or presence.
        let with_ics_imprint = r#"<w:rPr><w:iCs/><w:imprint/></w:rPr>"#;
        assert_eq!(
            merge_rpr_with_inline(Some(with_ics_imprint), &style, false, true, None),
            r#"<w:rPr><w:i/><w:iCs/><w:imprint/></w:rPr>"#
        );

        // <w:b>, <w:i>, <w:vertAlign> inside <w:rPrChange> must not suppress live formatting
        // or cause insertion inside <w:rPrChange>.
        let with_rpr_change = concat!(
            r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/>"#,
            r#"<w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:b/><w:i/><w:vertAlign w:val="superscript"/></w:rPr>"#,
            r#"</w:rPrChange></w:rPr>"#,
        );
        let merged =
            merge_rpr_with_inline(Some(with_rpr_change), &style, true, true, Some("subscript"));
        let expected = concat!(
            r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:b/><w:bCs/><w:i/><w:iCs/><w:vertAlign w:val="subscript"/>"#,
            r#"<w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:b/><w:i/><w:vertAlign w:val="superscript"/></w:rPr>"#,
            r#"</w:rPrChange></w:rPr>"#,
        );
        assert_eq!(merged, expected);

        // Self-closing <w:rPr/> expands cleanly.
        assert_eq!(
            merge_rpr_with_inline(Some("<w:rPr/>"), &style, true, true, None),
            "<w:rPr><w:b/><w:bCs/><w:i/><w:iCs/></w:rPr>"
        );
    }
}
