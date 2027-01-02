use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, decode_attr_lossy, escape_xml_attr, escape_xml_text,
    verify_well_formed_xml,
};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::format::{
    AlignKind, LineNumberStyleSpec, LineSpacingSpec, normalize_color, pt_to_half_pt,
};
use crate::meta::{ensure_override_in_ct, ensure_rel_in_rels};
use crate::ooxml_props::{parse_raw_children, ppr_rank, rpr_rank, upsert_ranked_child};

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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TocKind {
    #[default]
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

    /// Builds a Word TOC/TOF/LOT field instruction honoring optional outline level range
    /// (`levels`, e.g. `"1-2"`, `"1-3"`, `"1-4"`) and custom/localized caption label
    /// (`label`, e.g. `"Figure"`, `"Table"`, `"Extended Data Fig."`, `"图"`, `"表"`, `"附图"`, `"附表"`).
    pub fn field_instruction_with_opts(
        self,
        levels: Option<&str>,
        label: Option<&str>,
    ) -> Result<String, ReviewError> {
        let levels_clean = levels.map(str::trim).filter(|s| !s.is_empty());
        let label_clean = label.map(str::trim).filter(|s| !s.is_empty());

        if let Some(lvl) = levels_clean {
            let (min_l, max_l) = parse_toc_level_range(lvl)?;
            if self == Self::Toc {
                return Ok(format!(r#" TOC \o "{min_l}-{max_l}" \h \z \u "#));
            }
        }
        if let Some(lbl) = label_clean {
            if lbl.contains('"') || lbl.contains('\r') || lbl.contains('\n') {
                return Err(ReviewError::Edit(format!(
                    "invalid TOC caption label '{lbl}': must not contain quotes or newlines"
                )));
            }
            return Ok(format!(r#" TOC \h \z \c "{lbl}" "#));
        }

        Ok(self.field_instruction().to_string())
    }
}

/// Parses a TOC outline level specification like `"1-3"`, `"1–4"`, or `"2"` into `(min, max)` in `1..=9`.
pub fn parse_toc_level_range(raw: &str) -> Result<(u8, u8), ReviewError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ReviewError::Edit("TOC levels cannot be empty".to_string()));
    }
    let normalized = trimmed.replace('–', "-");
    if let Some((a, b)) = normalized.split_once('-') {
        let min_l = a.trim().parse::<u8>().map_err(|_| {
            ReviewError::Edit(format!(
                "invalid TOC levels '{raw}' (expected range like '1-3')"
            ))
        })?;
        let max_l = b.trim().parse::<u8>().map_err(|_| {
            ReviewError::Edit(format!(
                "invalid TOC levels '{raw}' (expected range like '1-3')"
            ))
        })?;
        if !(1..=9).contains(&min_l) || !(1..=9).contains(&max_l) || min_l > max_l {
            return Err(ReviewError::Edit(format!(
                "invalid TOC level bounds '{raw}' (must satisfy 1 <= min <= max <= 9)"
            )));
        }
        Ok((min_l, max_l))
    } else {
        let max_l = normalized.parse::<u8>().map_err(|_| {
            ReviewError::Edit(format!(
                "invalid TOC levels '{raw}' (expected '1-3' or '1..9')"
            ))
        })?;
        if !(1..=9).contains(&max_l) {
            return Err(ReviewError::Edit(format!(
                "invalid TOC level '{raw}' (must be in 1..=9)"
            )));
        }
        Ok((1, max_l))
    }
}

/// Options controlling [`insert_toc_field_with_opts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocInsertOptions {
    /// Outline level range for `TocKind::Toc` (e.g. `"1-2"`, `"1-3"`, `"1-4"`).
    #[serde(default)]
    pub levels: Option<String>,
    /// Custom or localized caption label for `TocKind::Tof` / `TocKind::Lot`
    /// (e.g. `"Figure"`, `"Table"`, `"Extended Data Fig."`, `"图"`, `"表"`, `"附图"`, `"附表"`).
    #[serde(default)]
    pub label: Option<String>,
    /// When `true`, immediately populate cached TOC/TOF/LOT entries and heading/caption bookmarks.
    #[serde(default)]
    pub populate: bool,
    /// When `true`, wrap the inserted TOC (and optional title) inside a standard `<w:sdt>` container.
    #[serde(default)]
    pub wrap_sdt: bool,
}

/// Summary returned by [`insert_or_refresh_toc_field_with_opts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocInsertReport {
    pub kind: TocKind,
    pub populated: bool,
    pub wrap_sdt: bool,
    #[serde(default)]
    pub refreshed_existing: bool,
    pub toc_fields_updated: usize,
    pub sdt_toc_fields_updated: usize,
    pub entries_populated: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

const STYLE_ALIAS_GROUPS: &[&[&str]] = &[
    &["标题", "標題", "title"],
    &["副标题", "副標題", "subtitle"],
    &["正文", "normal"],
    &["题注", "題注", "caption"],
    &["参考文献", "參考文獻", "bibliography", "references"],
    &["摘要", "abstract"],
    &["关键词", "關鍵詞", "keywords"],
    &["图表目录", "圖表目錄", "table of figures", "tableoffigures"],
    &["页眉", "頁眉", "header"],
    &["页脚", "頁腳", "footer"],
    &["脚注文本", "腳註文本", "footnote text", "footnotetext"],
    &["尾注文本", "尾註文本", "endnote text", "endnotetext"],
];

fn numbered_style_alias_group(req_compact: &str) -> Option<Vec<String>> {
    for prefixes in [
        &["heading", "标题", "標題"][..],
        &["toc", "目录", "目錄"][..],
    ] {
        for p in prefixes {
            if let Some(rest) = req_compact.strip_prefix(p)
                && let Ok(level) = rest.parse::<u8>()
                && (1..=9).contains(&level)
            {
                return Some(
                    prefixes
                        .iter()
                        .flat_map(|pref| [format!("{pref} {level}"), format!("{pref}{level}")])
                        .collect(),
                );
            }
        }
    }
    None
}

fn resolve_alias_candidates<S: AsRef<str>>(styles: &[StyleDef], aliases: &[S]) -> Option<String> {
    for alias in aliases {
        let a_norm = normalize_style_key(alias.as_ref());
        let a_compact = a_norm.replace(' ', "");
        if let Some(s) = styles.iter().find(|s| {
            let id_n = normalize_style_key(&s.style_id);
            id_n == a_norm || id_n.replace(' ', "") == a_compact
        }) {
            return Some(s.style_id.clone());
        }
    }
    for alias in aliases {
        let a_norm = normalize_style_key(alias.as_ref());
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
    None
}

fn normalize_style_key(s: &str) -> String {
    s.trim().to_ascii_lowercase()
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
                if qn.as_ref() == "w:style" && !in_style {
                    in_style = true;
                    style_depth = 1;
                    cur_id = wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default();
                    cur_type = wordx_span::attr_value_strict(e, "w:type").unwrap_or_default();
                    cur_default = wordx_span::attr_value_strict(e, "w:default")
                        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on"));
                    cur_name = None;
                    cur_based_on = None;
                } else if in_style {
                    style_depth += 1;
                    if style_depth == 2 {
                        match qn.as_ref() {
                            "w:name" => cur_name = wordx_span::attr_value_strict(e, "w:val"),
                            "w:basedOn" => cur_based_on = wordx_span::attr_value_strict(e, "w:val"),
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "w:style" && !in_style {
                    let id = wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default();
                    if !id.is_empty() {
                        styles.push(StyleDef {
                            style_id: id,
                            style_type: wordx_span::attr_value_strict(e, "w:type")
                                .unwrap_or_default(),
                            name: None,
                            based_on: None,
                            is_default: wordx_span::attr_value_strict(e, "w:default")
                                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
                        });
                    }
                } else if in_style && style_depth == 1 {
                    match qn.as_ref() {
                        "w:name" => cur_name = wordx_span::attr_value_strict(e, "w:val"),
                        "w:basedOn" => cur_based_on = wordx_span::attr_value_strict(e, "w:val"),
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
    if let Some(s) = styles.iter().find(|s| s.name.as_deref() == Some(trimmed)) {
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
    if let Some(group) = numbered_style_alias_group(&req_compact)
        && let Some(found) = resolve_alias_candidates(&styles, &group)
    {
        return Some(found);
    }
    for group in STYLE_ALIAS_GROUPS {
        let in_group = group.iter().any(|alias| {
            let a_norm = normalize_style_key(alias);
            a_norm == req_norm || a_norm.replace(' ', "") == req_compact
        });
        if !in_group {
            continue;
        }
        if let Some(found) = resolve_alias_candidates(&styles, group) {
            return Some(found);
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
                if depth == 1
                    && e.name().as_ref() == "w:style"
                    && wordx_span::attr_value_strict(e, "w:styleId").as_deref() == Some(style_id)
                {
                    target_start = Some(ev_start);
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1
                    && e.name().as_ref() == "w:style"
                    && wordx_span::attr_value_strict(e, "w:styleId").as_deref() == Some(style_id)
                {
                    return Ok(Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    }));
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 1
                    && e.name().as_ref() == "w:style"
                    && let Some(st) = target_start.take()
                {
                    return Ok(Some(ByteSpan {
                        start: st,
                        end: ev_end,
                    }));
                }
            }
            _ => {}
        }
    }

    Ok(None)
}

fn validate_style_font_size_pt(pt: f32) -> Result<u16, ReviewError> {
    if !pt.is_finite() || pt <= 0.0 || pt > 1638.0 {
        return Err(ReviewError::Edit(format!(
            "invalid font size {pt} pt (expected finite 0 < pt <= 1638)"
        )));
    }
    Ok(pt_to_half_pt(pt))
}

fn validate_line_spacing_attrs(ls: LineSpacingSpec) -> Result<(String, &'static str), ReviewError> {
    match ls {
        LineSpacingSpec::Multiple(m) => {
            if !m.is_finite() || m <= 0.0 {
                return Err(ReviewError::Edit(format!(
                    "invalid line spacing multiplier {m} (must be finite and positive)"
                )));
            }
            Ok((((m * 240.0).round().max(1.0) as u32).to_string(), "auto"))
        }
        LineSpacingSpec::ExactPt(pt) => {
            if !pt.is_finite() || pt <= 0.0 {
                return Err(ReviewError::Edit(format!(
                    "invalid exact line spacing {pt} pt (must be finite and positive)"
                )));
            }
            Ok((((pt * 20.0).round().max(1.0) as u32).to_string(), "exact"))
        }
        LineSpacingSpec::AtLeastPt(pt) => {
            if !pt.is_finite() || pt <= 0.0 {
                return Err(ReviewError::Edit(format!(
                    "invalid at-least line spacing {pt} pt (must be finite and positive)"
                )));
            }
            Ok((((pt * 20.0).round().max(1.0) as u32).to_string(), "atLeast"))
        }
    }
}

fn find_styles_close_or_empty(styles_xml: &str) -> (Option<usize>, Option<ByteSpan>) {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            break;
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let _ = e;
                depth += 1;
            }
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == "w:styles" => {
                return (
                    None,
                    Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    }),
                );
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.name().as_ref() == "w:styles" {
                    return (Some(ev_start), None);
                }
            }
            _ => {}
        }
    }
    (None, None)
}

fn apply_styles_patches_with_tail(
    styles_xml: &str,
    mut patches: PatchSet,
    tail_xml: &str,
) -> Result<String, ReviewError> {
    if !tail_xml.is_empty() {
        let (close_pos, empty_root) = find_styles_close_or_empty(styles_xml);
        if let Some(pos) = close_pos {
            patches.insert_at(pos, tail_xml.to_string());
        } else if let Some(sp) = empty_root {
            let prefix = sp.slice(styles_xml).trim_end_matches("/>").trim_end();
            patches.replace(sp, format!("{prefix}>{tail_xml}</w:styles>"));
        } else {
            return Err(ReviewError::Edit(
                "missing </w:styles> closing tag in styles.xml".to_string(),
            ));
        }
    }
    if patches.is_empty() {
        return Ok(styles_xml.to_string());
    }
    let out = patches.apply(styles_xml)?;
    verify_well_formed_xml(&out)?;
    Ok(out)
}

fn parse_elem_attrs(raw: Option<&str>) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    if let Some(xml) = raw {
        let mut reader = Reader::from_str(xml);
        if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
            for attr in e.attributes().flatten() {
                attrs.push((attr.key.as_ref().to_string(), decode_attr_lossy(&attr)));
            }
        }
    }
    attrs
}

fn set_xml_attr(attrs: &mut Vec<(String, String)>, key: &str, val: String) {
    if let Some((_, existing)) = attrs.iter_mut().find(|(k, _)| k == key) {
        *existing = val;
    } else {
        attrs.push((key.to_string(), val));
    }
}

fn render_empty_xml_elem(tag: &str, attrs: &[(String, String)]) -> String {
    let mut out = format!("<{tag}");
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str(r#"=""#);
        out.push_str(&escape_xml_attr(v));
        out.push('"');
    }
    out.push_str("/>");
    out
}

/// ECMA-376 `CT_Style` child sequence rank (`w:locked`/`w:personal*`/metadata < `w:pPr`
/// < `w:rPr` < `w:tblPr` < `w:trPr` < `w:tcPr` < `w:tblStylePr`).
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
        "w:locked" => 12,
        "w:personal" => 13,
        "w:personalCompose" => 14,
        "w:personalReply" => 15,
        "w:rsid" => 16,
        "w:pPr" => 20,
        "w:rPr" => 21,
        "w:tblPr" => 22,
        "w:trPr" => 23,
        "w:tcPr" => 24,
        "w:tblStylePr" => 25,
        _ => 18,
    }
}

fn merge_style_ppr(
    existing_ppr: Option<&str>,
    spec: &StyleSpec,
) -> Result<Option<String>, ReviewError> {
    let has_updates = spec.line_spacing.is_some()
        || spec.space_before_twips.is_some()
        || spec.space_after_twips.is_some()
        || spec.first_line_twips.is_some()
        || spec.align.is_some();
    if !has_updates {
        return Ok(None);
    }

    let (ppr_open, mut ppr_children) = if let Some(raw) = existing_ppr {
        parse_raw_children(raw)?
    } else {
        ("<w:pPr>".to_string(), Vec::new())
    };

    if spec.line_spacing.is_some()
        || spec.space_before_twips.is_some()
        || spec.space_after_twips.is_some()
    {
        let existing_spacing = ppr_children
            .iter()
            .find(|(n, _)| n == "w:spacing")
            .map(|(_, r)| r.as_str());
        let mut attrs = parse_elem_attrs(existing_spacing);
        if let Some(b) = spec.space_before_twips {
            set_xml_attr(&mut attrs, "w:before", b.to_string());
        }
        if let Some(a) = spec.space_after_twips {
            set_xml_attr(&mut attrs, "w:after", a.to_string());
        }
        if let Some(ls) = spec.line_spacing {
            let (val, rule) = validate_line_spacing_attrs(ls)?;
            set_xml_attr(&mut attrs, "w:line", val);
            set_xml_attr(&mut attrs, "w:lineRule", rule.to_string());
        }
        upsert_ranked_child(
            &mut ppr_children,
            "w:spacing",
            render_empty_xml_elem("w:spacing", &attrs),
            ppr_rank,
        );
    }

    if let Some(fl) = spec.first_line_twips {
        let existing_ind = ppr_children
            .iter()
            .find(|(n, _)| n == "w:ind")
            .map(|(_, r)| r.as_str());
        let mut attrs = parse_elem_attrs(existing_ind);
        attrs.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "w:hanging" | "w:hangingChars" | "w:firstLineChars"
            )
        });
        set_xml_attr(&mut attrs, "w:firstLine", fl.to_string());
        upsert_ranked_child(
            &mut ppr_children,
            "w:ind",
            render_empty_xml_elem("w:ind", &attrs),
            ppr_rank,
        );
    }

    if let Some(al) = spec.align {
        let jc = al.as_w_val();
        upsert_ranked_child(
            &mut ppr_children,
            "w:jc",
            format!(r#"<w:jc w:val="{jc}"/>"#),
            ppr_rank,
        );
    }

    let inner: String = ppr_children.into_iter().map(|(_, r)| r).collect();
    if inner.is_empty() {
        Ok(None)
    } else {
        Ok(Some(format!("{ppr_open}{inner}</w:pPr>")))
    }
}

fn merge_style_rpr(
    existing_rpr: Option<&str>,
    spec: &StyleSpec,
) -> Result<Option<String>, ReviewError> {
    let has_updates = spec.font.is_some()
        || spec.east_asia_font.is_some()
        || spec.bold.is_some()
        || spec.italic.is_some()
        || spec.color.is_some()
        || spec.size_pt.is_some();
    if !has_updates {
        return Ok(None);
    }

    let (rpr_open, mut rpr_children) = if let Some(raw) = existing_rpr {
        parse_raw_children(raw)?
    } else {
        ("<w:rPr>".to_string(), Vec::new())
    };

    if spec.font.is_some() || spec.east_asia_font.is_some() {
        let existing_rfonts = rpr_children
            .iter()
            .find(|(n, _)| n == "w:rFonts")
            .map(|(_, r)| r.as_str());
        let new_rfonts = merge_rfonts_opts(
            existing_rfonts,
            spec.font.as_deref(),
            spec.east_asia_font.as_deref(),
        );
        upsert_ranked_child(&mut rpr_children, "w:rFonts", new_rfonts, rpr_rank);
    }

    let set_toggle = |children: &mut Vec<(String, String)>, base: &str, cs: &str, on: bool| {
        let (b_xml, cs_xml) = if on {
            (format!("<{base}/>"), format!("<{cs}/>"))
        } else {
            (
                format!(r#"<{base} w:val="0"/>"#),
                format!(r#"<{cs} w:val="0"/>"#),
            )
        };
        upsert_ranked_child(children, base, b_xml, rpr_rank);
        upsert_ranked_child(children, cs, cs_xml, rpr_rank);
    };

    if let Some(b) = spec.bold {
        set_toggle(&mut rpr_children, "w:b", "w:bCs", b);
    }
    if let Some(i) = spec.italic {
        set_toggle(&mut rpr_children, "w:i", "w:iCs", i);
    }
    if let Some(ref c) = spec.color {
        let hex = normalize_color(c)?;
        upsert_ranked_child(
            &mut rpr_children,
            "w:color",
            format!(r#"<w:color w:val="{}"/>"#, escape_xml_attr(&hex)),
            rpr_rank,
        );
    }
    if let Some(pt) = spec.size_pt {
        let hp = validate_style_font_size_pt(pt)?;
        upsert_ranked_child(
            &mut rpr_children,
            "w:sz",
            format!(r#"<w:sz w:val="{hp}"/>"#),
            rpr_rank,
        );
        upsert_ranked_child(
            &mut rpr_children,
            "w:szCs",
            format!(r#"<w:szCs w:val="{hp}"/>"#),
            rpr_rank,
        );
    }

    let inner: String = rpr_children.into_iter().map(|(_, r)| r).collect();
    if inner.is_empty() {
        Ok(None)
    } else {
        Ok(Some(format!("{rpr_open}{inner}</w:rPr>")))
    }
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
        xml.push_str(&format!(
            r#"<w:basedOn w:val="{}"/>"#,
            escape_xml_attr(base)
        ));
    }
    xml.push_str("<w:qFormat/>");
    if let Some(ppr) = merge_style_ppr(None, spec)? {
        xml.push_str(&ppr);
    }
    if let Some(rpr) = merge_style_rpr(None, spec)? {
        xml.push_str(&rpr);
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
    if !matches!(
        style_type,
        "paragraph" | "character" | "table" | "numbering"
    ) {
        return Err(ReviewError::Edit(format!(
            "invalid style_type '{style_type}' (expected paragraph, character, table, or numbering)"
        )));
    }

    let mut patches = PatchSet::new();
    let mut tail_xml = String::new();
    if let Some(existing_span) = find_style_span(styles_xml, &spec.style_id)? {
        let existing = existing_span.slice(styles_xml);
        let merged = merge_existing_style(existing, spec)?;
        patches.replace(existing_span, merged);
    } else {
        tail_xml = build_new_style_xml(spec)?;
    }

    apply_styles_patches_with_tail(styles_xml, patches, &tail_xml)
}

fn merge_existing_style(existing_style_xml: &str, spec: &StyleSpec) -> Result<String, ReviewError> {
    let (open_tag, mut children) = parse_raw_children(existing_style_xml)?;

    if let Some(ref name) = spec.name {
        upsert_ranked_child(
            &mut children,
            "w:name",
            format!(r#"<w:name w:val="{}"/>"#, escape_xml_attr(name)),
            style_child_rank,
        );
    }
    if let Some(ref base) = spec.based_on {
        upsert_ranked_child(
            &mut children,
            "w:basedOn",
            format!(r#"<w:basedOn w:val="{}"/>"#, escape_xml_attr(base)),
            style_child_rank,
        );
    }

    let existing_ppr = children
        .iter()
        .find(|(n, _)| n == "w:pPr")
        .map(|(_, r)| r.as_str());
    if let Some(merged_ppr) = merge_style_ppr(existing_ppr, spec)? {
        upsert_ranked_child(&mut children, "w:pPr", merged_ppr, style_child_rank);
    }

    let existing_rpr = children
        .iter()
        .find(|(n, _)| n == "w:rPr")
        .map(|(_, r)| r.as_str());
    if let Some(merged_rpr) = merge_style_rpr(existing_rpr, spec)? {
        upsert_ranked_child(&mut children, "w:rPr", merged_rpr, style_child_rank);
    }

    let inner: String = children.into_iter().map(|(_, r)| r).collect();
    Ok(format!("{open_tag}{inner}</w:style>"))
}

fn patch_para_pstyle(
    para_xml: &str,
    para_base: usize,
    style_id: &str,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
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
    let mut pstyle_start: Option<usize> = None;
    let mut pstyle_span: Option<ByteSpan> = None;
    let mut ppr_depth = 0usize;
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
                if qn.as_ref() == "mc:Fallback" {
                    mc_fallback_depth += 1;
                } else if mc_fallback_depth == 0 {
                    if depth == 0 && qn.as_ref() == "w:p" {
                        p_open_end = Some(para_base + ev_end);
                    } else if depth == 1 && qn.as_ref() == "w:pPr" && ppr_span.is_none() {
                        ppr_depth = 1;
                        ppr_open_end = Some(para_base + ev_end);
                        ppr_span = Some(ByteSpan {
                            start: para_base + ev_start,
                            end: para_base + ev_end,
                        });
                    } else if ppr_depth == 1 && qn.as_ref() == "w:pStyle" {
                        pstyle_start = Some(para_base + ev_start);
                        ppr_depth += 1;
                    } else if ppr_depth > 0 {
                        ppr_depth += 1;
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if mc_fallback_depth == 0 {
                    if depth == 0 && qn.as_ref() == "w:p" {
                        p_is_empty = true;
                        p_open_str = para_xml[ev_start..ev_end].to_string();
                        break;
                    } else if depth == 1 && qn.as_ref() == "w:pPr" && ppr_span.is_none() {
                        ppr_is_empty = true;
                        ppr_open_str = para_xml[ev_start..ev_end].to_string();
                        ppr_span = Some(ByteSpan {
                            start: para_base + ev_start,
                            end: para_base + ev_end,
                        });
                    } else if ppr_depth == 1 && qn.as_ref() == "w:pStyle" {
                        pstyle_span = Some(ByteSpan {
                            start: para_base + ev_start,
                            end: para_base + ev_end,
                        });
                    }
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    mc_fallback_depth = mc_fallback_depth.saturating_sub(1);
                } else if mc_fallback_depth == 0 && ppr_depth > 0 {
                    if ppr_depth == 2 && qn.as_ref() == "w:pStyle" {
                        if let Some(st) = pstyle_start.take() {
                            pstyle_span = Some(ByteSpan {
                                start: st,
                                end: para_base + ev_end,
                            });
                        }
                    } else if ppr_depth == 1
                        && qn.as_ref() == "w:pPr"
                        && let Some(ref mut sp) = ppr_span
                    {
                        sp.end = para_base + ev_end;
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
        patch_para_pstyle(
            para.span.slice(doc_xml),
            para.span.start,
            style_id,
            &mut patches,
        )?;
    }
    Ok(patches.apply(doc_xml)?)
}

/// Pre-filtered multi-paragraph or unclosed complex field span used by
/// [`clear_direct_formatting_paras_into_patches`] to avoid scanning single-paragraph fields per run.
struct MultiParaField {
    start_para: usize,
    end_para: usize,
    in_textbox: bool,
    begin_start: usize,
    full_end: usize,
}

/// Strips direct run formatting overrides (`w:b`, `w:i`, `w:color`, `w:sz`, `w:rFonts`,
/// `w:highlight`, etc.) from the given paragraph `indices` using a pre-parsed [`DocumentIndex`],
/// while preserving `<m:oMath>`, `<w:fldChar>` complex fields, footnote/endnote/comment
/// references, drawings, and `<w:vertAlign>` (superscript/subscript).
///
/// Accumulates all `<w:rPr>` patches across `indices` into a single [`PatchSet`] and applies
/// them in one pass. Duplicate or unsorted indices are normalized before patching.
pub fn clear_direct_formatting_for_indices(
    doc_xml: &str,
    index: &DocumentIndex,
    indices: &[usize],
) -> Result<String, ReviewError> {
    if indices.is_empty() {
        return Ok(doc_xml.to_string());
    }
    let mut patches = PatchSet::new();
    clear_direct_formatting_paras_into_patches(doc_xml, index, indices, &mut patches)?;
    if patches.is_empty() {
        return Ok(doc_xml.to_string());
    }
    Ok(patches.apply(doc_xml)?)
}

/// Strips direct run formatting overrides from the specified paragraph indices,
/// appending patches into `patches` without reparsing `doc_xml`. Returns the base
/// paragraph indices that had at least one patch emitted.
pub fn clear_direct_formatting_paras_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    indices: &[usize],
    patches: &mut PatchSet,
) -> Result<Vec<usize>, ReviewError> {
    if indices.is_empty() {
        return Ok(Vec::new());
    }

    let para_count = index.paragraphs.len();
    let mut is_strictly_sorted = true;
    let mut prev: Option<usize> = None;
    for &idx in indices {
        if idx >= para_count {
            return Err(ReviewError::Edit(format!(
                "paragraph index p{idx} out of range (0..{para_count})"
            )));
        }
        if let Some(p) = prev
            && idx <= p
        {
            is_strictly_sorted = false;
        }
        prev = Some(idx);
    }

    let target_indices: Cow<'_, [usize]> = if is_strictly_sorted {
        Cow::Borrowed(indices)
    } else {
        let mut sorted = indices.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        Cow::Owned(sorted)
    };

    let multipar_fields: Vec<MultiParaField> = index
        .fields
        .iter()
        .filter_map(|f| {
            let start_para = f.para_idx?;
            let end_para = f.end_para_idx.unwrap_or(usize::MAX);
            if start_para < end_para {
                let in_textbox = index
                    .paragraphs
                    .get(start_para)
                    .is_some_and(|fp| fp.in_textbox);
                Some(MultiParaField {
                    start_para,
                    end_para,
                    in_textbox,
                    begin_start: f.begin_run_span.start,
                    full_end: f.full_span.end,
                })
            } else {
                None
            }
        })
        .collect();

    let is_in_multipar_field = |abs_run_start: usize, para_idx: usize, para_in_txbx: bool| {
        if multipar_fields.is_empty() {
            return false;
        }
        multipar_fields.iter().any(|f| {
            f.in_textbox == para_in_txbx
                && f.start_para < para_idx
                && para_idx <= f.end_para
                && abs_run_start >= f.begin_start
                && abs_run_start < f.full_end
        })
    };

    let mut modified_paras = Vec::new();
    for &p_idx in target_indices.as_ref() {
        let para = &index.paragraphs[p_idx];
        let before_len = patches.len();
        let para_has_multipar_field = !multipar_fields.is_empty()
            && multipar_fields.iter().any(|f| {
                f.in_textbox == para.in_textbox
                    && f.start_para < para.index
                    && para.index <= f.end_para
            });
        let p_xml = para.span.slice(doc_xml);
        let p_base = para.span.start;
        let mut reader = Reader::from_str(p_xml);
        reader.config_mut().trim_text(false);

        let mut p_depth = 0usize;
        let mut math_depth = 0usize;
        let mut ppr_depth = 0usize;
        let mut mc_fallback_depth = 0usize;
        let mut fld_depth = 0usize;
        let mut fld_simple_depth = 0usize;

        let mut run_depth = 0usize;
        let mut run_protected = false;
        let mut rpr_depth = 0usize;
        let mut rpr_start = 0usize;
        let mut vert_align_start: Option<usize> = None;
        let mut vert_align_xml: Option<String> = None;
        let mut run_rpr_target: Option<(ByteSpan, Option<String>)> = None;

        let handle_fld_char_event =
            |e: &quick_xml::events::BytesStart<'_>, fld_d: &mut usize, prot: &mut bool| {
                if let Some(ft) = wordx_span::attr_value_strict(e, "w:fldCharType") {
                    if ft == "begin" {
                        *fld_d += 1;
                        *prot = true;
                    } else if ft == "end" {
                        *fld_d = fld_d.saturating_sub(1);
                        *prot = true;
                    }
                }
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
                        mc_fallback_depth += 1;
                        continue;
                    }
                    if mc_fallback_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == "w:p" {
                        p_depth += 1;
                        continue;
                    }
                    if p_depth != 1 {
                        continue;
                    }
                    if matches!(qn.as_ref(), "m:oMath" | "m:oMathPara") {
                        math_depth += 1;
                        continue;
                    }
                    if math_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == "w:pPr" && run_depth == 0 {
                        ppr_depth += 1;
                        continue;
                    }
                    if ppr_depth > 0 {
                        continue;
                    }

                    match qn.as_ref() {
                        "w:fldSimple" => {
                            fld_simple_depth += 1;
                            if run_depth > 0 {
                                run_protected = true;
                            }
                        }
                        "w:r" => {
                            run_depth += 1;
                            if run_depth == 1 {
                                let abs_run_start = p_base + ev_start;
                                run_protected = fld_depth > 0
                                    || fld_simple_depth > 0
                                    || (para_has_multipar_field
                                        && is_in_multipar_field(
                                            abs_run_start,
                                            para.index,
                                            para.in_textbox,
                                        ));
                                run_rpr_target = None;
                                vert_align_start = None;
                                vert_align_xml = None;
                            }
                        }
                        "w:rPr" if run_depth == 1 && !run_protected && rpr_depth == 0 => {
                            rpr_depth = 1;
                            rpr_start = p_base + ev_start;
                            vert_align_start = None;
                            vert_align_xml = None;
                        }
                        "w:vertAlign" if run_depth == 1 && rpr_depth == 1 => {
                            vert_align_start = Some(ev_start);
                            rpr_depth += 1;
                        }
                        "w:fldChar" if run_depth == 1 => {
                            handle_fld_char_event(e, &mut fld_depth, &mut run_protected);
                        }
                        "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:commentReference"
                        | "w:drawing"
                        | "w:pict"
                        | "w:object"
                        | "w:instrText"
                            if run_depth == 1 =>
                        {
                            run_protected = true;
                        }
                        _ if run_depth == 1 && rpr_depth > 0 => rpr_depth += 1,
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if mc_fallback_depth > 0 || p_depth != 1 || math_depth > 0 || ppr_depth > 0 {
                        continue;
                    }
                    match e.name().as_ref() {
                        "w:fldChar" => {
                            if run_depth == 1 {
                                handle_fld_char_event(e, &mut fld_depth, &mut run_protected);
                            } else if run_depth == 0 {
                                let mut dummy = false;
                                handle_fld_char_event(e, &mut fld_depth, &mut dummy);
                            }
                        }
                        "w:vertAlign" if run_depth == 1 && rpr_depth == 1 => {
                            vert_align_xml = Some(p_xml[ev_start..ev_end].to_string());
                        }
                        "w:rPr" if run_depth == 1 && !run_protected && rpr_depth == 0 => {
                            run_rpr_target = Some((
                                ByteSpan {
                                    start: p_base + ev_start,
                                    end: p_base + ev_end,
                                },
                                None,
                            ));
                        }
                        "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:commentReference"
                        | "w:drawing"
                        | "w:pict"
                        | "w:object"
                            if run_depth == 1 =>
                        {
                            run_protected = true;
                        }
                        _ => {}
                    }
                }
                Event::End(ref e) => {
                    let qn = e.name();
                    if qn.as_ref() == "mc:Fallback" {
                        mc_fallback_depth = mc_fallback_depth.saturating_sub(1);
                        continue;
                    }
                    if mc_fallback_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == "w:p" {
                        p_depth = p_depth.saturating_sub(1);
                        continue;
                    }
                    if p_depth != 1 {
                        continue;
                    }
                    if matches!(qn.as_ref(), "m:oMath" | "m:oMathPara") {
                        math_depth = math_depth.saturating_sub(1);
                        continue;
                    }
                    if math_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == "w:pPr" && ppr_depth > 0 {
                        ppr_depth -= 1;
                        continue;
                    }
                    if ppr_depth > 0 {
                        continue;
                    }
                    if qn.as_ref() == "w:fldSimple" {
                        fld_simple_depth = fld_simple_depth.saturating_sub(1);
                        continue;
                    }

                    if run_depth == 1 && rpr_depth > 0 {
                        if rpr_depth == 2 && qn.as_ref() == "w:vertAlign" {
                            if let Some(vst) = vert_align_start.take() {
                                vert_align_xml = Some(p_xml[vst..ev_end].to_string());
                            }
                        } else if rpr_depth == 1 && qn.as_ref() == "w:rPr" {
                            run_rpr_target = Some((
                                ByteSpan {
                                    start: rpr_start,
                                    end: p_base + ev_end,
                                },
                                vert_align_xml.take(),
                            ));
                        }
                        rpr_depth -= 1;
                    } else if qn.as_ref() == "w:r" && run_depth > 0 {
                        run_depth -= 1;
                        if run_depth == 0 {
                            if !run_protected {
                                if let Some((sp, va)) = run_rpr_target.take() {
                                    match va {
                                        Some(v) => {
                                            patches.replace(sp, format!("<w:rPr>{v}</w:rPr>"))
                                        }
                                        None => patches.delete(sp),
                                    }
                                }
                            } else {
                                run_rpr_target = None;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if patches.len() > before_len {
            modified_paras.push(p_idx);
        }
    }

    Ok(modified_paras)
}

/// Strips direct run formatting overrides from paragraphs `[range_start .. range_end)`,
/// appending patches into `patches` without reparsing `doc_xml`.
pub fn clear_direct_formatting_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    range_start: usize,
    range_end: usize,
    patches: &mut PatchSet,
) -> Result<Vec<usize>, ReviewError> {
    if range_start > range_end {
        return Err(ReviewError::Edit(format!(
            "invalid paragraph range {range_start}..{range_end}"
        )));
    }
    if range_start >= index.paragraphs.len() {
        return Err(ReviewError::Edit(format!(
            "range_start p{range_start} out of range (0..{})",
            index.paragraphs.len()
        )));
    }
    if range_start == range_end {
        return Ok(Vec::new());
    }
    let end = range_end.min(index.paragraphs.len());
    let target_indices: Vec<usize> = (range_start..end).collect();
    clear_direct_formatting_paras_into_patches(doc_xml, index, &target_indices, patches)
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
    let mut patches = PatchSet::new();
    clear_direct_formatting_into_patches(doc_xml, &index, range_start, range_end, &mut patches)?;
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
    insert_toc_field_with_opts(
        doc_xml,
        after_para,
        kind,
        title,
        &TocInsertOptions::default(),
        None,
    )
}

/// Inserts a Word `TOC`, `TOF`, or `LOT` complex field after `after_para`, supporting
/// custom outline levels (`opts.levels`), localized/custom caption labels (`opts.label`),
/// optional SDT wrapping (`opts.wrap_sdt`), and optional immediate pure-Rust cached
/// entry population (`opts.populate`).
pub fn insert_toc_field_with_opts(
    doc_xml: &str,
    after_para: &ParaSelector,
    kind: TocKind,
    title: Option<&str>,
    opts: &TocInsertOptions,
    styles_xml: Option<&str>,
) -> Result<String, ReviewError> {
    insert_or_refresh_toc_field_with_opts(doc_xml, Some(after_para), kind, title, opts, styles_xml)
        .map(|(xml, _)| xml)
}

/// Inserts a new Word `TOC`/`TOF`/`LOT` complex field or, when `after_para` is `None` and a
/// matching field already exists (including inside `<w:sdt>`), refreshes the existing field
/// in-place instead of inserting at `p0` or creating a duplicate.
pub fn insert_or_refresh_toc_field_with_opts(
    doc_xml: &str,
    after_para: Option<&ParaSelector>,
    kind: TocKind,
    title: Option<&str>,
    opts: &TocInsertOptions,
    styles_xml: Option<&str>,
) -> Result<(String, TocInsertReport), ReviewError> {
    let raw_instr =
        kind.field_instruction_with_opts(opts.levels.as_deref(), opts.label.as_deref())?;
    let index = DocumentIndex::parse(doc_xml)?;
    let has_existing = crate::xref::has_toc_field_for_kind(&index, kind, opts.label.as_deref());

    if after_para.is_none() && has_existing {
        let sync_opts = crate::xref::TocSyncOptions {
            levels: if kind == TocKind::Toc {
                opts.levels.clone()
            } else {
                None
            },
            label: if kind != TocKind::Toc {
                opts.label.clone()
            } else {
                None
            },
            dry_run: false,
        };
        let (refreshed, sync_rep) =
            crate::xref::sync_toc_fields_with_opts(doc_xml, styles_xml, &sync_opts)?;
        return Ok((
            refreshed,
            TocInsertReport {
                kind,
                populated: true,
                wrap_sdt: opts.wrap_sdt,
                refreshed_existing: true,
                toc_fields_updated: sync_rep.toc_fields_updated,
                sdt_toc_fields_updated: sync_rep.sdt_toc_fields_updated,
                entries_populated: sync_rep.entries_populated,
                warnings: Vec::new(),
            },
        ));
    }

    let mut warnings = Vec::new();
    if after_para.is_some() && has_existing {
        let kind_label = match kind {
            TocKind::Toc => "TOC",
            TocKind::Tof => "TOF",
            TocKind::Lot => "LOT",
        };
        warnings.push(format!(
            "document already contains an existing {kind_label} field; inserted an additional {kind_label} field because an explicit target paragraph was specified"
        ));
    }

    let default_sel = ParaSelector::Index(0);
    let target_sel = after_para.unwrap_or(&default_sel);
    let para = resolve_paragraph(&index, target_sel)?;
    if para.in_textbox || para.in_table {
        return Err(ReviewError::Edit(format!(
            "cannot insert TOC/TOF/LOT field inside table or textbox paragraph p{}",
            para.index
        )));
    }

    let mut content_xml = String::new();
    if let Some(t) = title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            content_xml.push_str(&format!(
                r#"<w:p><w:r><w:rPr><w:b/><w:bCs/></w:rPr><w:t>{}</w:t></w:r></w:p>"#,
                escape_xml_text(trimmed)
            ));
        }
    }

    let begin_fld_char = if opts.populate {
        r#"<w:fldChar w:fldCharType="begin"/>"#
    } else {
        r#"<w:fldChar w:fldCharType="begin" w:dirty="true"/>"#
    };
    let instr = escape_xml_text(&raw_instr);
    content_xml.push_str(&format!(
        concat!(
            r#"<w:p>"#,
            r#"<w:r>{}</w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>Update fields in Microsoft Word to populate.</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p>"#,
        ),
        begin_fld_char, instr
    ));

    let insert_xml = if opts.wrap_sdt {
        let gallery = match kind {
            TocKind::Toc => "Table of Contents",
            TocKind::Tof | TocKind::Lot => "Table of Figures",
        };
        let sdt_id = next_sdt_id(doc_xml, &index);
        format!(
            concat!(
                r#"<w:sdt><w:sdtPr><w:id w:val="{id}"/>"#,
                r#"<w:docPartObj><w:docPartGallery w:val="{gallery}"/><w:docPartUnique/></w:docPartObj>"#,
                r#"</w:sdtPr><w:sdtContent>{content}</w:sdtContent></w:sdt>"#
            ),
            id = sdt_id,
            gallery = gallery,
            content = content_xml,
        )
    } else {
        content_xml
    };

    let mut patches = PatchSet::new();
    patches.insert_at(para.span.end, insert_xml);
    let inserted = patches.apply(doc_xml)?;
    if opts.populate {
        let (populated, sync_rep) = crate::xref::sync_toc_fields(&inserted, styles_xml)?;
        Ok((
            populated,
            TocInsertReport {
                kind,
                populated: true,
                wrap_sdt: opts.wrap_sdt,
                refreshed_existing: false,
                toc_fields_updated: sync_rep.toc_fields_updated,
                sdt_toc_fields_updated: sync_rep.sdt_toc_fields_updated,
                entries_populated: sync_rep.entries_populated,
                warnings,
            },
        ))
    } else {
        Ok((
            inserted,
            TocInsertReport {
                kind,
                populated: false,
                wrap_sdt: opts.wrap_sdt,
                refreshed_existing: false,
                toc_fields_updated: 0,
                sdt_toc_fields_updated: 0,
                entries_populated: 0,
                warnings,
            },
        ))
    }
}

fn next_sdt_id(doc_xml: &str, index: &DocumentIndex) -> u64 {
    let mut used = BTreeSet::new();
    let mut reader = Reader::from_str(doc_xml);
    let mut fallback_depth = 0usize;
    let mut sdt_pr_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth == 0 {
                    match qn.as_ref() {
                        "w:sdtPr" => sdt_pr_depth += 1,
                        "w:id" if sdt_pr_depth > 0 => {
                            if let Some(id) = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|v| v.trim().parse::<u64>().ok())
                            {
                                used.insert(id);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(ref e))
                if fallback_depth == 0 && sdt_pr_depth > 0 && e.name().as_ref() == "w:id" =>
            {
                if let Some(id) = wordx_span::attr_value_strict(e, "w:val")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                {
                    used.insert(id);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 && qn.as_ref() == "w:sdtPr" {
                    sdt_pr_depth = sdt_pr_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    let mut candidate = 1_000_000 + index.paragraphs.len() as u64 + 1;
    while used.contains(&candidate) {
        candidate = candidate.saturating_add(1);
    }
    candidate
}

const DEFAULT_STYLES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"></w:styles>"#;
const STYLES_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml";
const STYLES_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles";
const THEME_CONTENT_TYPE: &str = "application/vnd.openxmlformats-officedocument.theme+xml";
const THEME_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";

/// Options controlling [`import_styles_xml`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleImportOptions {
    pub style_ids: Vec<String>,
    pub overwrite: bool,
}

/// Summary of style and theme import across `word/styles.xml` and `word/theme/theme1.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleImportReport {
    pub imported_styles: Vec<String>,
    pub overwritten_styles: Vec<String>,
    pub skipped_styles: Vec<String>,
    pub transitive_dependencies: Vec<String>,
    pub theme_imported: bool,
}

struct ParsedStyleItem {
    style_id: String,
    deps: Vec<String>,
    raw_xml: String,
}

struct ParsedStylesContainer {
    open_tag: String,
    doc_defaults: Option<String>,
    latent_styles: Option<String>,
    styles: Vec<ParsedStyleItem>,
}

fn parse_styles_container(styles_xml: &str) -> Result<ParsedStylesContainer, ReviewError> {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut open_tag = String::new();
    let mut doc_defaults: Option<String> = None;
    let mut latent_styles: Option<String> = None;
    let mut styles = Vec::new();

    let mut depth = 0usize;
    let mut active_kind: Option<&'static str> = None;
    let mut active_start = 0usize;
    let mut active_style_id = String::new();
    let mut active_deps: Vec<String> = Vec::new();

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
                if depth == 0 && qn.as_ref() == "w:styles" {
                    open_tag = styles_xml[ev_start..ev_end].to_string();
                } else if depth == 1 {
                    match qn.as_ref() {
                        "w:docDefaults" => {
                            active_kind = Some("docDefaults");
                            active_start = ev_start;
                        }
                        "w:latentStyles" => {
                            active_kind = Some("latentStyles");
                            active_start = ev_start;
                        }
                        "w:style" => {
                            active_kind = Some("style");
                            active_start = ev_start;
                            active_style_id =
                                wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default();
                            active_deps.clear();
                        }
                        _ => {}
                    }
                } else if depth == 2
                    && active_kind == Some("style")
                    && matches!(qn.as_ref(), "w:basedOn" | "w:link" | "w:next")
                    && let Some(dep) = wordx_span::attr_value_strict(e, "w:val")
                    && !dep.is_empty()
                    && !active_deps.contains(&dep)
                {
                    active_deps.push(dep);
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if depth == 0 && qn.as_ref() == "w:styles" {
                    open_tag = format!(
                        "{}>",
                        styles_xml[ev_start..ev_end]
                            .trim_end_matches("/>")
                            .trim_end()
                    );
                    break;
                } else if depth == 1 {
                    let raw = styles_xml[ev_start..ev_end].to_string();
                    match qn.as_ref() {
                        "w:docDefaults" => doc_defaults = Some(raw),
                        "w:latentStyles" => latent_styles = Some(raw),
                        "w:style" => {
                            let id =
                                wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default();
                            if !id.is_empty() {
                                styles.push(ParsedStyleItem {
                                    style_id: id,
                                    deps: Vec::new(),
                                    raw_xml: raw,
                                });
                            }
                        }
                        _ => {}
                    }
                } else if depth == 2
                    && active_kind == Some("style")
                    && matches!(qn.as_ref(), "w:basedOn" | "w:link" | "w:next")
                    && let Some(dep) = wordx_span::attr_value_strict(e, "w:val")
                    && !dep.is_empty()
                    && !active_deps.contains(&dep)
                {
                    active_deps.push(dep);
                }
            }
            Event::End(_) => {
                if depth == 2
                    && let Some(kind) = active_kind.take()
                {
                    let raw = styles_xml[active_start..ev_end].to_string();
                    match kind {
                        "docDefaults" => doc_defaults = Some(raw),
                        "latentStyles" => latent_styles = Some(raw),
                        "style" => {
                            let id = std::mem::take(&mut active_style_id);
                            let deps = std::mem::take(&mut active_deps);
                            if !id.is_empty() {
                                styles.push(ParsedStyleItem {
                                    style_id: id,
                                    deps,
                                    raw_xml: raw,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if open_tag.is_empty() {
        return Err(ReviewError::Xml(
            "missing <w:styles> root element".to_string(),
        ));
    }

    Ok(ParsedStylesContainer {
        open_tag,
        doc_defaults,
        latent_styles,
        styles,
    })
}

fn merge_styles_open_tag_xmlns(target_open_tag: &str, ref_open_tag: &str) -> String {
    let mut existing_keys: BTreeSet<String> = BTreeSet::new();
    let mut t_reader = Reader::from_str(target_open_tag);
    if let Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) = t_reader.read_event() {
        for attr in e.attributes().flatten() {
            existing_keys.insert(attr.key.as_ref().to_string());
        }
    }
    let mut reader = Reader::from_str(ref_open_tag);
    let mut extra_attrs = String::new();
    if let Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) = reader.read_event() {
        for attr in e.attributes().flatten() {
            let key = attr.key.as_ref();
            if (key == "xmlns" || key.starts_with("xmlns:")) && !existing_keys.contains(key) {
                extra_attrs.push_str(&format!(
                    r#" {key}="{}""#,
                    escape_xml_attr(&decode_attr_lossy(&attr))
                ));
            }
        }
    }
    if extra_attrs.is_empty() {
        return target_open_tag.to_string();
    }
    let trimmed = target_open_tag.trim_end();
    if let Some(prefix) = trimmed.strip_suffix("/>") {
        format!("{prefix}{extra_attrs}>")
    } else if let Some(prefix) = trimmed.strip_suffix('>') {
        format!("{prefix}{extra_attrs}>")
    } else {
        target_open_tag.to_string()
    }
}

/// Imports missing or overwritten `<w:style>` definitions (including transitive `basedOn`,
/// `link`, and `next` dependencies) from `ref_styles_xml` into `target_styles_xml` in strict
/// ECMA-376 `CT_Styles` element order (`docDefaults`, `latentStyles`, `style`).
pub fn import_styles_xml(
    target_styles_xml: Option<&str>,
    ref_styles_xml: &str,
    opts: &StyleImportOptions,
) -> Result<(String, StyleImportReport), ReviewError> {
    let ref_parsed = parse_styles_container(ref_styles_xml)?;
    let mut ref_by_id: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, st) in ref_parsed.styles.iter().enumerate() {
        ref_by_id.insert(st.style_id.clone(), idx);
    }

    let mut initial_ids = Vec::new();
    if opts.style_ids.is_empty() {
        for st in &ref_parsed.styles {
            initial_ids.push(st.style_id.clone());
        }
    } else {
        for req in &opts.style_ids {
            let trimmed = req.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resolved = if ref_by_id.contains_key(trimmed) {
                Some(trimmed.to_string())
            } else if let Some(ci) = ref_parsed
                .styles
                .iter()
                .find(|s| s.style_id.eq_ignore_ascii_case(trimmed))
            {
                Some(ci.style_id.clone())
            } else {
                resolve_style_id(ref_styles_xml, trimmed)
            };
            let Some(id) = resolved else {
                return Err(ReviewError::Edit(format!(
                    "requested style '{trimmed}' not found in reference styles.xml"
                )));
            };
            if !initial_ids.contains(&id) {
                initial_ids.push(id);
            }
        }
    }

    // Transitive BFS over basedOn / link / next dependencies with cycle protection.
    let initial_set: BTreeSet<String> = initial_ids.iter().cloned().collect();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for id in &initial_ids {
        if visited.insert(id.clone()) {
            queue.push_back(id.clone());
        }
    }
    let mut closure_ids: Vec<String> = Vec::new();
    let mut transitive_deps: Vec<String> = Vec::new();
    while let Some(cur_id) = queue.pop_front() {
        closure_ids.push(cur_id.clone());
        if !initial_set.contains(&cur_id) {
            transitive_deps.push(cur_id.clone());
        }
        if let Some(&idx) = ref_by_id.get(&cur_id) {
            for dep in &ref_parsed.styles[idx].deps {
                if ref_by_id.contains_key(dep) && visited.insert(dep.clone()) {
                    queue.push_back(dep.clone());
                }
            }
        }
    }

    let mut target_parsed =
        parse_styles_container(target_styles_xml.unwrap_or(DEFAULT_STYLES_XML))?;
    let merged_open = merge_styles_open_tag_xmlns(&target_parsed.open_tag, &ref_parsed.open_tag);
    let mut copied_doc_defaults = false;
    let mut copied_latent_styles = false;
    if opts.style_ids.is_empty() {
        if target_parsed.doc_defaults.is_none() && ref_parsed.doc_defaults.is_some() {
            target_parsed.doc_defaults = ref_parsed.doc_defaults.clone();
            copied_doc_defaults = true;
        }
        if target_parsed.latent_styles.is_none() && ref_parsed.latent_styles.is_some() {
            target_parsed.latent_styles = ref_parsed.latent_styles.clone();
            copied_latent_styles = true;
        }
    }

    let mut report = StyleImportReport {
        transitive_dependencies: transitive_deps,
        ..Default::default()
    };

    for id in closure_ids {
        let Some(&ref_idx) = ref_by_id.get(&id) else {
            continue;
        };
        let ref_raw = ref_parsed.styles[ref_idx].raw_xml.clone();
        if let Some(pos) = target_parsed.styles.iter().position(|s| s.style_id == id) {
            if opts.overwrite {
                target_parsed.styles[pos].raw_xml = ref_raw;
                report.overwritten_styles.push(id);
            } else {
                report.skipped_styles.push(id);
            }
        } else {
            target_parsed.styles.push(ParsedStyleItem {
                style_id: id.clone(),
                deps: Vec::new(),
                raw_xml: ref_raw,
            });
            report.imported_styles.push(id);
        }
    }

    if let Some(orig_target) = target_styles_xml
        && report.imported_styles.is_empty()
        && report.overwritten_styles.is_empty()
        && !copied_doc_defaults
        && !copied_latent_styles
    {
        return Ok((orig_target.to_string(), report));
    }

    let mut out = String::from(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#);
    out.push_str(&merged_open);
    if let Some(ref dd) = target_parsed.doc_defaults {
        out.push_str(dd);
    }
    if let Some(ref ls) = target_parsed.latent_styles {
        out.push_str(ls);
    }
    for st in target_parsed.styles {
        out.push_str(&st.raw_xml);
    }
    out.push_str("</w:styles>");
    verify_well_formed_xml(&out)?;
    Ok((out, report))
}

/// Ensures `[Content_Types].xml` registers `word/styles.xml`.
pub fn ensure_styles_in_content_types(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    ensure_override_in_ct(ct_xml, "/word/styles.xml", STYLES_CONTENT_TYPE)
}

/// Ensures `word/_rels/document.xml.rels` links `styles.xml`.
pub fn ensure_styles_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    ensure_rel_in_rels(rels_xml, STYLES_REL_TYPE, "styles.xml")
}

/// Ensures `[Content_Types].xml` registers `word/theme/theme1.xml`.
pub fn ensure_theme_in_content_types(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    ensure_override_in_ct(ct_xml, "/word/theme/theme1.xml", THEME_CONTENT_TYPE)
}

/// Ensures `word/_rels/document.xml.rels` links `theme/theme1.xml`.
pub fn ensure_theme_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    ensure_rel_in_rels(rels_xml, THEME_REL_TYPE, "theme/theme1.xml")
}

/// Minimal valid `word/styles.xml` skeleton used when syncing `LineNumber` on a package
/// without an existing `word/styles.xml`.
pub fn default_minimal_styles_xml() -> &'static str {
    concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="character" w:default="1" w:styleId="DefaultParagraphFont">"#,
        r#"<w:name w:val="Default Paragraph Font"/><w:uiPriority w:val="1"/><w:semiHidden/><w:unhideWhenUsed/>"#,
        r#"</w:style></w:styles>"#,
    )
}

fn merge_rfonts_tag(existing: Option<&str>, font: Option<&str>, east_asia: Option<&str>) -> String {
    let trimmed_font = font.map(str::trim);
    let trimmed_ea = east_asia.map(str::trim);
    merge_rfonts_opts(existing, trimmed_font, trimmed_ea)
}

fn build_line_number_rpr(
    existing_rpr: Option<&str>,
    spec: &LineNumberStyleSpec,
) -> Result<String, ReviewError> {
    let mut children = if let Some(raw) = existing_rpr {
        parse_raw_children(raw)?.1
    } else {
        Vec::new()
    };

    if spec.font.is_some() || spec.east_asia.is_some() {
        let existing_rfonts = children
            .iter()
            .find(|(n, _)| n == "w:rFonts")
            .map(|(_, r)| r.as_str());
        let new_rfonts = merge_rfonts_tag(
            existing_rfonts,
            spec.font.as_deref(),
            spec.east_asia.as_deref(),
        );
        upsert_ranked_child(&mut children, "w:rFonts", new_rfonts, rpr_rank);
    }
    if let Some(ref c) = spec.color {
        let hex = normalize_color(c)?;
        upsert_ranked_child(
            &mut children,
            "w:color",
            format!(r#"<w:color w:val="{}"/>"#, escape_xml_attr(&hex)),
            rpr_rank,
        );
    }
    if let Some(pt) = spec.size_pt {
        let hp = validate_style_font_size_pt(pt)?;
        upsert_ranked_child(
            &mut children,
            "w:sz",
            format!(r#"<w:sz w:val="{hp}"/>"#),
            rpr_rank,
        );
        upsert_ranked_child(
            &mut children,
            "w:szCs",
            format!(r#"<w:szCs w:val="{hp}"/>"#),
            rpr_rank,
        );
    }

    let inner: String = children.into_iter().map(|(_, r)| r).collect();
    if inner.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("<w:rPr>{inner}</w:rPr>"))
    }
}

/// Creates or updates the `<w:style w:type="character" w:styleId="LineNumber">`
/// character style in `word/styles.xml` using strict ECMA-376 `CT_Style` and `CT_RPr` ordering.
pub fn sync_line_number_character_style(
    styles_xml: &str,
    spec: &LineNumberStyleSpec,
) -> Result<String, ReviewError> {
    let mut patches = PatchSet::new();
    let mut tail_xml = String::new();
    if let Some(existing_span) = find_style_span(styles_xml, "LineNumber")? {
        let existing = existing_span.slice(styles_xml);
        let (open_tag, mut children) = parse_raw_children(existing)?;

        if !children.iter().any(|(n, _)| n == "w:name") {
            upsert_ranked_child(
                &mut children,
                "w:name",
                r#"<w:name w:val="line number"/>"#.to_string(),
                style_child_rank,
            );
        }
        if !children.iter().any(|(n, _)| n == "w:basedOn") {
            upsert_ranked_child(
                &mut children,
                "w:basedOn",
                r#"<w:basedOn w:val="DefaultParagraphFont"/>"#.to_string(),
                style_child_rank,
            );
        }
        let existing_rpr = children
            .iter()
            .find(|(n, _)| n == "w:rPr")
            .map(|(_, r)| r.as_str());
        let new_rpr = build_line_number_rpr(existing_rpr, spec)?;
        if !new_rpr.is_empty() {
            upsert_ranked_child(&mut children, "w:rPr", new_rpr, style_child_rank);
        }
        let inner: String = children.into_iter().map(|(_, r)| r).collect();
        patches.replace(existing_span, format!("{open_tag}{inner}</w:style>"));
    } else {
        let rpr_xml = build_line_number_rpr(None, spec)?;
        tail_xml = format!(
            r#"<w:style w:type="character" w:styleId="LineNumber"><w:name w:val="line number"/><w:basedOn w:val="DefaultParagraphFont"/>{rpr_xml}</w:style>"#
        );
    }

    apply_styles_patches_with_tail(styles_xml, patches, &tail_xml)
}

const DEFAULT_TOC_LATIN_FONT: &str = "Times New Roman";
const DEFAULT_TOC_CJK_FONT: &str = "SimSun";

/// Options controlling [`harden_toc_styles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardenTocStylesOptions {
    /// Latin font family (defaults to `"Times New Roman"` when `None` or empty).
    #[serde(default)]
    pub font: Option<String>,
    /// East Asian (CJK) font family (defaults to `"SimSun"` when `None` or empty).
    #[serde(default)]
    pub east_asia_font: Option<String>,
    /// Also harden/create `TableofFigures` alongside `TOC1`..`TOC3` (defaults to `true`).
    #[serde(default = "default_true")]
    pub include_table_of_figures: bool,
    /// Inclusive TOC level range `(min, max)` (defaults to `(1, 3)` when `None`).
    #[serde(default)]
    pub levels: Option<(u8, u8)>,
    /// When `true`, compute preview XML and report without persisting changes.
    #[serde(default)]
    pub dry_run: bool,
}

fn default_true() -> bool {
    true
}

impl Default for HardenTocStylesOptions {
    fn default() -> Self {
        Self {
            font: None,
            east_asia_font: None,
            include_table_of_figures: true,
            levels: None,
            dry_run: false,
        }
    }
}

/// Summary returned by [`harden_toc_styles`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardenTocStylesReport {
    pub tab_pos_twips: u32,
    pub page_width_twips: u32,
    pub margin_left_twips: u32,
    pub margin_right_twips: u32,
    pub latin_font: String,
    pub east_asia_font: String,
    pub updated_styles: Vec<String>,
    pub created_styles: Vec<String>,
    pub dry_run: bool,
}

fn merge_rfonts_explicit(existing: Option<&str>, latin: &str, east_asia: &str) -> String {
    let mut attrs: BTreeMap<String, String> = BTreeMap::new();
    if let Some(raw) = existing {
        let mut reader = Reader::from_str(raw);
        if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
            for attr in e.attributes().flatten() {
                let k = attr.key.as_ref();
                if matches!(
                    k,
                    "w:asciiTheme" | "w:hAnsiTheme" | "w:eastAsiaTheme" | "w:cstheme" | "w:csTheme"
                ) {
                    continue;
                }
                attrs.insert(k.to_string(), decode_attr_lossy(&attr));
            }
        }
    }
    attrs.insert("w:ascii".to_string(), latin.to_string());
    attrs.insert("w:hAnsi".to_string(), latin.to_string());
    attrs.insert("w:cs".to_string(), latin.to_string());
    attrs.insert("w:eastAsia".to_string(), east_asia.to_string());
    let rendered: Vec<String> = attrs
        .into_iter()
        .map(|(k, v)| format!(r#"{k}="{}""#, escape_xml_attr(&v)))
        .collect();
    format!("<w:rFonts {}/>", rendered.join(" "))
}

fn build_toc_tabs_xml(existing_tabs: Option<&str>, tab_pos: u32) -> Result<String, ReviewError> {
    let mut kept_tabs: Vec<String> = Vec::new();
    if let Some(raw) = existing_tabs {
        let (_, children) = parse_raw_children(raw)?;
        for (name, child_raw) in children {
            if name != "w:tab" {
                continue;
            }
            let mut reader = Reader::from_str(&child_raw);
            if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
                let val = wordx_span::attr_value_strict(&e, "w:val").unwrap_or_default();
                if val.eq_ignore_ascii_case("right") || val.eq_ignore_ascii_case("clear") {
                    continue;
                }
                let pos_ok = wordx_span::attr_value_strict(&e, "w:pos")
                    .and_then(|p| p.trim().parse::<u32>().ok())
                    .is_some_and(|p| p < tab_pos);
                if pos_ok {
                    kept_tabs.push(child_raw);
                }
            }
        }
    }
    kept_tabs.push(format!(
        r#"<w:tab w:val="right" w:leader="dot" w:pos="{tab_pos}"/>"#
    ));
    Ok(format!("<w:tabs>{}</w:tabs>", kept_tabs.join("")))
}

fn harden_existing_toc_style_xml(
    existing_style_xml: &str,
    tab_pos: u32,
    latin_font: &str,
    east_asia_font: &str,
) -> Result<String, ReviewError> {
    let (open_tag, mut children) = parse_raw_children(existing_style_xml)?;

    let existing_ppr = children
        .iter()
        .find(|(n, _)| n == "w:pPr")
        .map(|(_, r)| r.as_str());
    let (ppr_open, mut ppr_children) = if let Some(raw) = existing_ppr {
        parse_raw_children(raw)?
    } else {
        ("<w:pPr>".to_string(), Vec::new())
    };
    let existing_tabs = ppr_children
        .iter()
        .find(|(n, _)| n == "w:tabs")
        .map(|(_, r)| r.as_str());
    let new_tabs = build_toc_tabs_xml(existing_tabs, tab_pos)?;
    upsert_ranked_child(&mut ppr_children, "w:tabs", new_tabs, ppr_rank);
    let ppr_inner: String = ppr_children.into_iter().map(|(_, r)| r).collect();
    upsert_ranked_child(
        &mut children,
        "w:pPr",
        format!("{ppr_open}{ppr_inner}</w:pPr>"),
        style_child_rank,
    );

    let existing_rpr = children
        .iter()
        .find(|(n, _)| n == "w:rPr")
        .map(|(_, r)| r.as_str());
    let (rpr_open, mut rpr_children) = if let Some(raw) = existing_rpr {
        parse_raw_children(raw)?
    } else {
        ("<w:rPr>".to_string(), Vec::new())
    };
    let existing_rfonts = rpr_children
        .iter()
        .find(|(n, _)| n == "w:rFonts")
        .map(|(_, r)| r.as_str());
    let new_rfonts = merge_rfonts_explicit(existing_rfonts, latin_font, east_asia_font);
    upsert_ranked_child(&mut rpr_children, "w:rFonts", new_rfonts, rpr_rank);
    let rpr_inner: String = rpr_children.into_iter().map(|(_, r)| r).collect();
    upsert_ranked_child(
        &mut children,
        "w:rPr",
        format!("{rpr_open}{rpr_inner}</w:rPr>"),
        style_child_rank,
    );

    let inner: String = children.into_iter().map(|(_, r)| r).collect();
    Ok(format!("{open_tag}{inner}</w:style>"))
}

fn build_new_toc_style_xml(
    style_id: &str,
    display_name: &str,
    based_on: Option<&str>,
    indent_left_twips: Option<u32>,
    tab_pos: u32,
    latin_font: &str,
    east_asia_font: &str,
) -> String {
    let mut xml = format!(
        r#"<w:style w:type="paragraph" w:styleId="{}"><w:name w:val="{}"/>"#,
        escape_xml_attr(style_id),
        escape_xml_attr(display_name)
    );
    if let Some(base) = based_on {
        let eb = escape_xml_attr(base);
        xml.push_str(&format!(
            r#"<w:basedOn w:val="{eb}"/><w:next w:val="{eb}"/>"#
        ));
    }
    xml.push_str(r#"<w:autoRedefine/><w:uiPriority w:val="39"/><w:unhideWhenUsed/>"#);
    xml.push_str(&format!(
        r#"<w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="{tab_pos}"/></w:tabs>"#
    ));
    if let Some(ind) = indent_left_twips {
        xml.push_str(&format!(r#"<w:ind w:left="{ind}"/>"#));
    }
    xml.push_str("</w:pPr>");
    let rfonts = merge_rfonts_explicit(None, latin_font, east_asia_font);
    xml.push_str(&format!("<w:rPr>{rfonts}</w:rPr></w:style>"));
    xml
}

fn resolve_paragraph_style_id(styles_xml: &str, target: &str) -> Option<String> {
    let resolved = resolve_style_id(styles_xml, target)?;
    let styles = list_styles(styles_xml).ok()?;
    styles
        .into_iter()
        .find(|s| {
            s.style_id == resolved && (s.style_type == "paragraph" || s.style_type.is_empty())
        })
        .map(|s| s.style_id)
}

fn compute_toc_tab_stop_metrics(doc_xml: &str) -> Result<(u32, u32, u32, u32), ReviewError> {
    let sections = crate::layout::list_sections(doc_xml)?;
    let toc_para_idx = DocumentIndex::parse(doc_xml).ok().and_then(|idx| {
        idx.fields.iter().find_map(|f| {
            let kw = f.instr_text.split_whitespace().next()?;
            if kw.eq_ignore_ascii_case("TOC")
                || kw.eq_ignore_ascii_case("TOF")
                || kw.eq_ignore_ascii_case("LOT")
            {
                f.para_idx
            } else {
                None
            }
        })
    });

    let chosen = match toc_para_idx {
        Some(p_idx) => sections
            .iter()
            .find(|s| s.para_idx.is_none_or(|end_p| p_idx <= end_p))
            .or_else(|| sections.first()),
        None => sections.first(),
    };

    let (tab_pos, pg_w, mar_left, mar_right, mar_gutter) =
        crate::layout::section_content_metrics(chosen);
    if tab_pos == 0 {
        return Err(ReviewError::Edit(format!(
            "invalid page geometry for TOC tab stop: pgSz w={pg_w} <= left({mar_left}) + right({mar_right}) + gutter({mar_gutter})"
        )));
    }
    Ok((tab_pos, pg_w, mar_left, mar_right))
}

/// Hardens `TOC1`–`TOC3` (and optionally `TableofFigures`) in `word/styles.xml` with
/// explicit Latin + CJK `<w:rFonts>` and a right-aligned dot-leader `<w:tab>` at the
/// active section's printable width (`pg_w - mar_left - mar_right - gutter` in twips).
pub fn harden_toc_styles(
    doc_xml: &str,
    styles_xml: &str,
    opts: &HardenTocStylesOptions,
) -> Result<(String, HardenTocStylesReport), ReviewError> {
    let (min_lvl, max_lvl) = opts.levels.unwrap_or((1, 3));
    if !(1..=9).contains(&min_lvl) || !(1..=9).contains(&max_lvl) || min_lvl > max_lvl {
        return Err(ReviewError::Edit(format!(
            "invalid TOC level bounds ({min_lvl}, {max_lvl}) (must satisfy 1 <= min <= max <= 9)"
        )));
    }

    let base_styles_xml = if styles_xml.trim().is_empty() {
        DEFAULT_STYLES_XML
    } else {
        styles_xml
    };

    let (tab_pos_twips, page_width_twips, margin_left_twips, margin_right_twips) =
        compute_toc_tab_stop_metrics(doc_xml)?;
    let latin_font = opts
        .font
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOC_LATIN_FONT)
        .to_string();
    let east_asia_font = opts
        .east_asia_font
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOC_CJK_FONT)
        .to_string();

    let normal_id = resolve_paragraph_style_id(base_styles_xml, "Normal");
    let mut targets: Vec<(String, String, Option<u32>)> = (min_lvl..=max_lvl)
        .map(|lvl| {
            let indent = (lvl > 1).then(|| u32::from(lvl - 1) * 240);
            (format!("TOC{lvl}"), format!("toc {lvl}"), indent)
        })
        .collect();
    if opts.include_table_of_figures {
        targets.push((
            "TableofFigures".to_string(),
            "table of figures".to_string(),
            None,
        ));
    }

    let mut patches = PatchSet::new();
    let mut updated_styles = Vec::new();
    let mut created_styles = Vec::new();
    let mut new_styles_buf = String::new();
    let mut seen_resolved: BTreeSet<String> = BTreeSet::new();

    for (canonical_id, display_name, default_indent) in &targets {
        if let Some(resolved_id) = resolve_paragraph_style_id(base_styles_xml, canonical_id) {
            if !seen_resolved.insert(resolved_id.clone()) {
                continue;
            }
            if let Some(existing_span) = find_style_span(base_styles_xml, &resolved_id)? {
                let existing = existing_span.slice(base_styles_xml);
                let hardened = harden_existing_toc_style_xml(
                    existing,
                    tab_pos_twips,
                    &latin_font,
                    &east_asia_font,
                )?;
                if hardened != existing {
                    patches.replace(existing_span, hardened);
                    updated_styles.push(resolved_id);
                }
            }
        } else {
            seen_resolved.insert(canonical_id.clone());
            new_styles_buf.push_str(&build_new_toc_style_xml(
                canonical_id,
                display_name,
                normal_id.as_deref(),
                *default_indent,
                tab_pos_twips,
                &latin_font,
                &east_asia_font,
            ));
            created_styles.push(canonical_id.clone());
        }
    }

    let out_xml = if patches.is_empty() && new_styles_buf.is_empty() {
        styles_xml.to_string()
    } else {
        apply_styles_patches_with_tail(base_styles_xml, patches, &new_styles_buf)?
    };

    Ok((
        out_xml,
        HardenTocStylesReport {
            tab_pos_twips,
            page_width_twips,
            margin_left_twips,
            margin_right_twips,
            latin_font,
            east_asia_font,
            updated_styles,
            created_styles,
            dry_run: opts.dry_run,
        },
    ))
}

const DEFAULT_BIB_HANGING_TWIPS: u32 = 420;
const DEFAULT_BIB_SPACE_AFTER_TWIPS: u32 = 120;
const DEFAULT_BIB_LINE_TWIPS: u32 = 240;

fn default_bib_hanging_twips() -> u32 {
    DEFAULT_BIB_HANGING_TWIPS
}

/// Options controlling [`harden_bibliography_styles`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardenBibliographyStyleOptions {
    /// Latin font family (defaults to `"Times New Roman"` when `None` or empty).
    #[serde(default)]
    pub font: Option<String>,
    /// East Asian (CJK) font family (defaults to `"SimSun"` when `None` or empty).
    #[serde(default)]
    pub east_asia_font: Option<String>,
    /// Hanging indentation in twips applied to `w:left` and `w:hanging` (defaults to `420`).
    #[serde(default = "default_bib_hanging_twips")]
    pub hanging_twips: u32,
    /// Optional paragraph space before in twips (`w:before`).
    #[serde(default)]
    pub space_before_twips: Option<u32>,
    /// Optional paragraph space after in twips (`w:after`).
    #[serde(default)]
    pub space_after_twips: Option<u32>,
    /// Optional line spacing specification (`w:line` / `w:lineRule`).
    #[serde(default)]
    pub line_spacing: Option<LineSpacingSpec>,
    /// Optional font size in half-points (`w:sz` / `w:szCs`, e.g., `15` for 7.5pt / 六号).
    #[serde(default)]
    pub font_size_half_pt: Option<u32>,
    /// Create a `"Bibliography"` paragraph style if none is present (defaults to `true`).
    #[serde(default = "default_true")]
    pub create_if_missing: bool,
    /// Also create `"ZoteroBibliography"` if missing (defaults to `false`).
    #[serde(default)]
    pub create_zotero_bibliography: bool,
    /// When `true`, compute report without mutating `styles_xml`.
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for HardenBibliographyStyleOptions {
    fn default() -> Self {
        Self {
            font: None,
            east_asia_font: None,
            hanging_twips: DEFAULT_BIB_HANGING_TWIPS,
            space_before_twips: None,
            space_after_twips: None,
            line_spacing: None,
            font_size_half_pt: None,
            create_if_missing: true,
            create_zotero_bibliography: false,
            dry_run: false,
        }
    }
}

/// Summary returned by [`harden_bibliography_styles`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardenBibliographyStyleReport {
    pub latin_font: String,
    pub east_asia_font: String,
    pub hanging_twips: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size_half_pt: Option<u32>,
    pub styles_updated: usize,
    pub styles_created: usize,
    pub updated_styles: Vec<String>,
    pub created_styles: Vec<String>,
    pub unchanged_styles: Vec<String>,
    pub dry_run: bool,
}

fn normalize_bib_key(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .collect()
}

fn is_bibliography_style_alias(raw: &str) -> bool {
    matches!(
        normalize_bib_key(raw).as_str(),
        "bibliography" | "zoterobibliography" | "参考文献"
    )
}

fn is_zotero_bibliography_alias(raw: &str) -> bool {
    normalize_bib_key(raw) == "zoterobibliography"
}

fn rfonts_already_hardened(existing: Option<&str>, latin: &str, east_asia: &str) -> bool {
    let Some(raw) = existing else {
        return false;
    };
    let mut reader = Reader::from_str(raw);
    let (Ok(Event::Empty(e)) | Ok(Event::Start(e))) = reader.read_event() else {
        return false;
    };
    let mut ascii = None;
    let mut h_ansi = None;
    let mut cs = None;
    let mut ea = None;
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        if matches!(
            k,
            "w:asciiTheme" | "w:hAnsiTheme" | "w:eastAsiaTheme" | "w:cstheme" | "w:csTheme"
        ) {
            return false;
        }
        let val = decode_attr_lossy(&attr);
        match k {
            "w:ascii" => ascii = Some(val),
            "w:hAnsi" => h_ansi = Some(val),
            "w:cs" => cs = Some(val),
            "w:eastAsia" => ea = Some(val),
            _ => {}
        }
    }
    ascii.as_deref() == Some(latin)
        && h_ansi.as_deref() == Some(latin)
        && cs.as_deref() == Some(latin)
        && ea.as_deref() == Some(east_asia)
}

fn snap_to_grid_already_zero(existing: Option<&str>) -> bool {
    let Some(raw) = existing else {
        return false;
    };
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
        return wordx_span::attr_value_strict(&e, "w:val").is_some_and(|v| v.trim() == "0");
    }
    false
}

fn build_bib_ind_xml(existing: Option<&str>, hanging_twips: u32) -> (String, bool) {
    let target_str = hanging_twips.to_string();
    let mut attrs: BTreeMap<String, String> = BTreeMap::new();
    let mut already_matches = false;
    if let Some(raw) = existing {
        let mut reader = Reader::from_str(raw);
        if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
            let mut left = None;
            let mut hanging = None;
            let mut has_stale_attr = false;
            for attr in e.attributes().flatten() {
                let k = attr.key.as_ref().to_string();
                let v = decode_attr_lossy(&attr);
                match k.as_str() {
                    "w:left" => left = Some(v.clone()),
                    "w:hanging" => hanging = Some(v.clone()),
                    "w:firstLine" | "w:firstLineChars" | "w:leftChars" | "w:hangingChars" => {
                        has_stale_attr = true;
                        continue;
                    }
                    _ => {}
                }
                attrs.insert(k, v);
            }
            if left.as_deref() == Some(target_str.as_str())
                && hanging.as_deref() == Some(target_str.as_str())
                && !has_stale_attr
            {
                already_matches = true;
            }
        }
    }
    if already_matches && let Some(existing_str) = existing {
        return (existing_str.to_string(), false);
    }
    attrs.insert("w:left".to_string(), target_str.clone());
    attrs.insert("w:hanging".to_string(), target_str);
    let rendered: Vec<String> = attrs
        .into_iter()
        .map(|(k, v)| format!(r#"{k}="{}""#, escape_xml_attr(&v)))
        .collect();
    (format!("<w:ind {}/>", rendered.join(" ")), true)
}

fn build_bib_spacing_xml(
    existing: Option<&str>,
    opts: &HardenBibliographyStyleOptions,
) -> Result<(String, bool), ReviewError> {
    let has_explicit = opts.space_before_twips.is_some()
        || opts.space_after_twips.is_some()
        || opts.line_spacing.is_some();

    if let Some(raw) = existing {
        if !has_explicit {
            return Ok((raw.to_string(), false));
        }
        let mut attrs: BTreeMap<String, String> = BTreeMap::new();
        let mut reader = Reader::from_str(raw);
        if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
            for attr in e.attributes().flatten() {
                attrs.insert(attr.key.as_ref().to_string(), decode_attr_lossy(&attr));
            }
        }
        let mut changed = false;
        if let Some(b) = opts.space_before_twips {
            let bs = b.to_string();
            if attrs.get("w:before") != Some(&bs) {
                attrs.insert("w:before".to_string(), bs);
                changed = true;
            }
        }
        if let Some(a) = opts.space_after_twips {
            let as_str = a.to_string();
            if attrs.get("w:after") != Some(&as_str) {
                attrs.insert("w:after".to_string(), as_str);
                changed = true;
            }
        }
        if let Some(ls) = opts.line_spacing {
            let (lv, lr) = validate_line_spacing_attrs(ls)?;
            if attrs.get("w:line") != Some(&lv)
                || attrs.get("w:lineRule").map(String::as_str) != Some(lr)
            {
                attrs.insert("w:line".to_string(), lv);
                attrs.insert("w:lineRule".to_string(), lr.to_string());
                changed = true;
            }
        }
        if !changed {
            return Ok((raw.to_string(), false));
        }
        let rendered: Vec<String> = attrs
            .into_iter()
            .map(|(k, v)| format!(r#"{k}="{}""#, escape_xml_attr(&v)))
            .collect();
        return Ok((format!("<w:spacing {}/>", rendered.join(" ")), true));
    }

    let mut parts = Vec::new();
    if let Some(b) = opts.space_before_twips {
        parts.push(format!(r#"w:before="{b}""#));
    }
    let after = opts
        .space_after_twips
        .unwrap_or(DEFAULT_BIB_SPACE_AFTER_TWIPS);
    if opts.space_after_twips.is_some() || !has_explicit {
        parts.push(format!(r#"w:after="{after}""#));
    }
    if let Some(ls) = opts.line_spacing {
        let (lv, lr) = validate_line_spacing_attrs(ls)?;
        parts.push(format!(r#"w:line="{lv}" w:lineRule="{lr}""#));
    } else if !has_explicit {
        parts.push(format!(
            r#"w:line="{DEFAULT_BIB_LINE_TWIPS}" w:lineRule="auto""#
        ));
    }
    Ok((format!("<w:spacing {}/>", parts.join(" ")), true))
}

fn ensure_sorted_by_rank(children: &mut Vec<(String, String)>, rank_fn: fn(&str) -> u8) {
    let sorted = children
        .windows(2)
        .all(|w| rank_fn(&w[0].0) <= rank_fn(&w[1].0));
    if !sorted {
        children.sort_by_key(|(name, _)| rank_fn(name));
    }
}

fn sz_elem_already_matches(existing: Option<&str>, expected_half_pt: u32) -> bool {
    let Some(raw) = existing else {
        return false;
    };
    let expected = expected_half_pt.to_string();
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
        return wordx_span::attr_value_strict(&e, "w:val").is_some_and(|v| v.trim() == expected);
    }
    false
}

fn validate_font_size_half_pt(sz: u32) -> Result<(), ReviewError> {
    if sz == 0 || sz > 3276 {
        return Err(ReviewError::Edit(format!(
            "invalid font_size_half_pt {sz} (expected 1..=3276 half-points)"
        )));
    }
    Ok(())
}

fn harden_existing_bib_style_xml(
    existing_style_xml: &str,
    opts: &HardenBibliographyStyleOptions,
    latin_font: &str,
    east_asia_font: &str,
) -> Result<String, ReviewError> {
    let (open_tag, mut children) = parse_raw_children(existing_style_xml)?;

    // 1. Harden <w:pPr> in strict CT_PPr order: snapToGrid (23) -> spacing (24) -> ind (25)
    let existing_ppr = children
        .iter()
        .find(|(n, _)| n == "w:pPr")
        .map(|(_, r)| r.as_str())
        .map(str::to_string);
    let (ppr_open, mut ppr_children) = if let Some(ref raw) = existing_ppr {
        parse_raw_children(raw)?
    } else {
        ("<w:pPr>".to_string(), Vec::new())
    };

    let existing_snap = ppr_children
        .iter()
        .find(|(n, _)| n == "w:snapToGrid")
        .map(|(_, r)| r.as_str());
    if !snap_to_grid_already_zero(existing_snap) {
        upsert_ranked_child(
            &mut ppr_children,
            "w:snapToGrid",
            r#"<w:snapToGrid w:val="0"/>"#.to_string(),
            ppr_rank,
        );
    }

    let existing_spacing = ppr_children
        .iter()
        .find(|(n, _)| n == "w:spacing")
        .map(|(_, r)| r.as_str());
    let (spacing_xml, spacing_changed) = build_bib_spacing_xml(existing_spacing, opts)?;
    if spacing_changed {
        upsert_ranked_child(&mut ppr_children, "w:spacing", spacing_xml, ppr_rank);
    }

    let existing_ind = ppr_children
        .iter()
        .find(|(n, _)| n == "w:ind")
        .map(|(_, r)| r.as_str());
    let (ind_xml, ind_changed) = build_bib_ind_xml(existing_ind, opts.hanging_twips);
    if ind_changed {
        upsert_ranked_child(&mut ppr_children, "w:ind", ind_xml, ppr_rank);
    }

    ensure_sorted_by_rank(&mut ppr_children, ppr_rank);
    let ppr_inner: String = ppr_children.into_iter().map(|(_, r)| r).collect();
    let new_ppr = format!("{ppr_open}{ppr_inner}</w:pPr>");
    if existing_ppr.as_deref() != Some(new_ppr.as_str()) {
        upsert_ranked_child(&mut children, "w:pPr", new_ppr, style_child_rank);
    }

    // 2. Harden <w:rPr> in strict CT_RPr order: rFonts (2) -> ... -> sz (24) -> szCs (25)
    let existing_rpr = children
        .iter()
        .find(|(n, _)| n == "w:rPr")
        .map(|(_, r)| r.as_str())
        .map(str::to_string);
    let (rpr_open, mut rpr_children) = if let Some(ref raw) = existing_rpr {
        parse_raw_children(raw)?
    } else {
        ("<w:rPr>".to_string(), Vec::new())
    };
    let existing_rfonts = rpr_children
        .iter()
        .find(|(n, _)| n == "w:rFonts")
        .map(|(_, r)| r.as_str());
    if !rfonts_already_hardened(existing_rfonts, latin_font, east_asia_font) {
        let new_rfonts = merge_rfonts_explicit(existing_rfonts, latin_font, east_asia_font);
        upsert_ranked_child(&mut rpr_children, "w:rFonts", new_rfonts, rpr_rank);
    }
    if let Some(sz) = opts.font_size_half_pt {
        let existing_sz = rpr_children
            .iter()
            .find(|(n, _)| n == "w:sz")
            .map(|(_, r)| r.as_str());
        if !sz_elem_already_matches(existing_sz, sz) {
            upsert_ranked_child(
                &mut rpr_children,
                "w:sz",
                format!(r#"<w:sz w:val="{sz}"/>"#),
                rpr_rank,
            );
        }
        let existing_sz_cs = rpr_children
            .iter()
            .find(|(n, _)| n == "w:szCs")
            .map(|(_, r)| r.as_str());
        if !sz_elem_already_matches(existing_sz_cs, sz) {
            upsert_ranked_child(
                &mut rpr_children,
                "w:szCs",
                format!(r#"<w:szCs w:val="{sz}"/>"#),
                rpr_rank,
            );
        }
    }
    ensure_sorted_by_rank(&mut rpr_children, rpr_rank);
    let rpr_inner: String = rpr_children.into_iter().map(|(_, r)| r).collect();
    let new_rpr = format!("{rpr_open}{rpr_inner}</w:rPr>");
    if existing_rpr.as_deref() != Some(new_rpr.as_str()) {
        upsert_ranked_child(&mut children, "w:rPr", new_rpr, style_child_rank);
    }

    ensure_sorted_by_rank(&mut children, style_child_rank);
    let inner: String = children.into_iter().map(|(_, r)| r).collect();
    Ok(format!("{open_tag}{inner}</w:style>"))
}

fn build_new_bibliography_style_xml(
    style_id: &str,
    display_name: &str,
    based_on: Option<&str>,
    opts: &HardenBibliographyStyleOptions,
    latin_font: &str,
    east_asia_font: &str,
) -> Result<String, ReviewError> {
    let mut xml = format!(
        r#"<w:style w:type="paragraph" w:styleId="{}"><w:name w:val="{}"/>"#,
        escape_xml_attr(style_id),
        escape_xml_attr(display_name)
    );
    if let Some(base) = based_on {
        let eb = escape_xml_attr(base);
        xml.push_str(&format!(
            r#"<w:basedOn w:val="{eb}"/><w:next w:val="{eb}"/>"#
        ));
    }
    xml.push_str(r#"<w:uiPriority w:val="39"/><w:qFormat/>"#);
    let (spacing_xml, _) = build_bib_spacing_xml(None, opts)?;
    let hanging = opts.hanging_twips;
    xml.push_str(&format!(
        r#"<w:pPr><w:snapToGrid w:val="0"/>{spacing_xml}<w:ind w:left="{hanging}" w:hanging="{hanging}"/></w:pPr>"#
    ));
    let rfonts = merge_rfonts_explicit(None, latin_font, east_asia_font);
    let sz_xml = opts
        .font_size_half_pt
        .map(|sz| format!(r#"<w:sz w:val="{sz}"/><w:szCs w:val="{sz}"/>"#))
        .unwrap_or_default();
    xml.push_str(&format!("<w:rPr>{rfonts}{sz_xml}</w:rPr></w:style>"));
    Ok(xml)
}

/// Hardens `Bibliography` and/or `Zotero Bibliography` styles in `word/styles.xml`
/// with `<w:snapToGrid w:val="0"/>`, portable Latin/CJK `<w:rFonts>` (stripping theme
/// attributes), optional `<w:sz>`/`<w:szCs>` font size, hanging indentation
/// (`<w:ind w:left="..." w:hanging="..."/>`), and `<w:spacing>` in strict ECMA-376
/// `CT_Style` / `CT_PPr` / `CT_RPr` order.
///
/// Creates `"Bibliography"` if no bibliography style exists (when `opts.create_if_missing`
/// is `true`). When all targeted styles are already hardened (`styles_updated == 0` and
/// `styles_created == 0`), returns `styles_xml` unchanged (zero-touch).
pub fn harden_bibliography_styles(
    styles_xml: &str,
    opts: &HardenBibliographyStyleOptions,
) -> Result<(String, HardenBibliographyStyleReport), ReviewError> {
    if let Some(sz) = opts.font_size_half_pt {
        validate_font_size_half_pt(sz)?;
    }
    if let Some(ls) = opts.line_spacing {
        let _ = validate_line_spacing_attrs(ls)?;
    }

    let latin_font = opts
        .font
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOC_LATIN_FONT)
        .to_string();
    let east_asia_font = opts
        .east_asia_font
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOC_CJK_FONT)
        .to_string();

    let base_styles_xml = if styles_xml.trim().is_empty() {
        if opts.create_if_missing || opts.create_zotero_bibliography {
            DEFAULT_STYLES_XML
        } else {
            return Ok((
                styles_xml.to_string(),
                HardenBibliographyStyleReport {
                    latin_font,
                    east_asia_font,
                    hanging_twips: opts.hanging_twips,
                    font_size_half_pt: opts.font_size_half_pt,
                    dry_run: opts.dry_run,
                    ..Default::default()
                },
            ));
        }
    } else {
        styles_xml
    };

    let all_styles = list_styles(base_styles_xml)?;
    let mut target_ids: Vec<String> = Vec::new();
    let mut has_zotero_bib = false;

    for st in &all_styles {
        if !(st.style_type == "paragraph" || st.style_type.is_empty()) {
            continue;
        }
        let id_match = is_bibliography_style_alias(&st.style_id);
        let name_match = st.name.as_deref().is_some_and(is_bibliography_style_alias);
        if id_match || name_match {
            if is_zotero_bibliography_alias(&st.style_id)
                || st.name.as_deref().is_some_and(is_zotero_bibliography_alias)
            {
                has_zotero_bib = true;
            }
            if !target_ids.contains(&st.style_id) {
                target_ids.push(st.style_id.clone());
            }
        }
    }

    if target_ids.is_empty()
        && let Some(resolved) = resolve_paragraph_style_id(base_styles_xml, "Bibliography")
    {
        target_ids.push(resolved);
    }

    let mut patches = PatchSet::new();
    let mut updated_styles = Vec::new();
    let mut unchanged_styles = Vec::new();
    let mut created_styles = Vec::new();
    let mut new_styles_buf = String::new();

    for sid in &target_ids {
        if let Some(span) = find_style_span(base_styles_xml, sid)? {
            let existing = span.slice(base_styles_xml);
            let hardened =
                harden_existing_bib_style_xml(existing, opts, &latin_font, &east_asia_font)?;
            if hardened != existing {
                patches.replace(span, hardened);
                updated_styles.push(sid.clone());
            } else {
                unchanged_styles.push(sid.clone());
            }
        }
    }

    let normal_id = resolve_paragraph_style_id(base_styles_xml, "Normal");
    if target_ids.is_empty() && opts.create_if_missing {
        new_styles_buf.push_str(&build_new_bibliography_style_xml(
            "Bibliography",
            "Bibliography",
            normal_id.as_deref(),
            opts,
            &latin_font,
            &east_asia_font,
        )?);
        created_styles.push("Bibliography".to_string());
    }
    if opts.create_zotero_bibliography && !has_zotero_bib {
        new_styles_buf.push_str(&build_new_bibliography_style_xml(
            "ZoteroBibliography",
            "Zotero Bibliography",
            normal_id.as_deref(),
            opts,
            &latin_font,
            &east_asia_font,
        )?);
        created_styles.push("ZoteroBibliography".to_string());
    }

    let styles_updated = updated_styles.len();
    let styles_created = created_styles.len();

    let out_xml = if patches.is_empty() && new_styles_buf.is_empty() {
        styles_xml.to_string()
    } else {
        apply_styles_patches_with_tail(base_styles_xml, patches, &new_styles_buf)?
    };

    Ok((
        out_xml,
        HardenBibliographyStyleReport {
            latin_font,
            east_asia_font,
            hanging_twips: opts.hanging_twips,
            font_size_half_pt: opts.font_size_half_pt,
            styles_updated,
            styles_created,
            updated_styles,
            created_styles,
            unchanged_styles,
            dry_run: opts.dry_run,
        },
    ))
}

/// Options controlling [`harden_bibliography_paragraphs_with_opts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BibParaHardeningOptions {
    /// Optional font size in half-points (`w:sz` / `w:szCs`, e.g., `15` for 7.5pt / 六号)
    /// synchronized onto bibliography run `<w:rPr>` elements.
    #[serde(default)]
    pub font_size_half_pt: Option<u32>,
    /// When `true`, insert `<w:keepNext/>` on numbered CJK bibliography entries whose
    /// immediately following paragraph is an unnumbered parallel Latin/English entry.
    #[serde(default)]
    pub keep_next_bilingual: bool,
    /// When `true`, strip stale paragraph-level `w:firstLine`, `w:firstLineChars`,
    /// `w:leftChars`, `w:hangingChars`, and conflicting `w:hanging="0"` overrides on
    /// bibliography paragraphs.
    #[serde(default)]
    pub clear_first_line_indent: bool,
    /// Optional target hanging indent in twips used when rewriting stale `<w:ind>`
    /// attributes under `clear_first_line_indent`.
    #[serde(default)]
    pub hanging_twips: Option<u32>,
    /// Optional target Latin font (`w:ascii`, `w:hAnsi`, `w:cs`) applied when normalizing
    /// paragraph-mark `<w:pPr><w:rPr>`.
    #[serde(default)]
    pub latin_font: Option<String>,
    /// Optional target East Asian font (`w:eastAsia`) applied when normalizing
    /// paragraph-mark `<w:pPr><w:rPr>`.
    #[serde(default)]
    pub east_asia_font: Option<String>,
    /// When `true`, normalize existing `<w:pPr><w:rPr>` elements (and insert `<w:rPr>`
    /// when `font_size_half_pt` is set) on bibliography paragraphs.
    #[serde(default)]
    pub normalize_ppr_rpr: bool,
    /// When `true`, compute the report without mutating `doc_xml`.
    #[serde(default)]
    pub dry_run: bool,
}

/// Summary returned by [`harden_bibliography_paragraphs`] and
/// [`harden_bibliography_paragraphs_with_opts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BibParaHardeningReport {
    pub bib_paragraphs_scanned: usize,
    pub keep_next_added: usize,
    pub keep_next_para_indices: Vec<usize>,
    pub runs_resized: usize,
    pub paras_resized: usize,
    #[serde(default)]
    pub first_line_cleared: usize,
    #[serde(default)]
    pub ppr_rpr_normalized: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size_half_pt: Option<u32>,
    pub keep_next_bilingual: bool,
    pub dry_run: bool,
}

fn starts_with_bib_number(trimmed: &str) -> bool {
    let clean = trimmed
        .trim_start_matches(['\u{FEFF}', '\u{200B}'])
        .trim_start();
    if clean.is_empty() {
        return false;
    }

    // Bracketed numeric prefixes: [1], ［1］, 【1】
    for (open, close) in [('[', ']'), ('［', '］'), ('【', '】')] {
        if let Some(rest) = clean.strip_prefix(open) {
            let digits_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if (1..=4).contains(&digits_end)
                && let Some(after_close) = rest[digits_end..].strip_prefix(close)
            {
                return !after_close.trim().is_empty();
            }
            return false;
        }
    }

    // Plain numeric prefixes: `1. `, `1) `, `1、`, `1．`
    let digits_end = clean
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(clean.len());
    if !(1..=4).contains(&digits_end) {
        return false;
    }
    let after_digits = &clean[digits_end..];
    if let Some(rest) = after_digits
        .strip_prefix('.')
        .or_else(|| after_digits.strip_prefix(')'))
    {
        return rest.starts_with(char::is_whitespace) && !rest.trim().is_empty();
    }
    if let Some(rest) = after_digits
        .strip_prefix('、')
        .or_else(|| after_digits.strip_prefix('．'))
    {
        return !rest.trim().is_empty();
    }
    false
}

fn para_ppr_flags(para_xml: &str) -> (bool, bool) {
    if !para_xml.contains("<w:pPr") {
        return (false, false);
    }
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut has_num_pr = false;
    let mut has_heading_outline = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:p" => p_depth += 1,
                "w:pPr" if p_depth == 1 => ppr_depth += 1,
                "w:pPrChange" if ppr_depth > 0 => ppr_change_depth += 1,
                "w:numPr" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                    has_num_pr = true;
                }
                "w:outlineLvl"
                    if p_depth == 1
                        && ppr_depth == 1
                        && ppr_change_depth == 0
                        && wordx_span::attr_value_strict(e, "w:val")
                            .and_then(|v| v.trim().parse::<u8>().ok())
                            .is_some_and(|lvl| lvl <= 8) =>
                {
                    has_heading_outline = true;
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                match e.name().as_ref() {
                    "w:numPr" => has_num_pr = true,
                    "w:outlineLvl"
                        if wordx_span::attr_value_strict(e, "w:val")
                            .and_then(|v| v.trim().parse::<u8>().ok())
                            .is_some_and(|lvl| lvl <= 8) =>
                    {
                        has_heading_outline = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "w:pPrChange" if ppr_change_depth > 0 => ppr_change_depth -= 1,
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

    (has_num_pr, has_heading_outline)
}

fn is_bib_section_heading(trimmed: &str) -> bool {
    let clean = trimmed.trim_start_matches(['\u{FEFF}', '\u{200B}']).trim();
    if clean.is_empty()
        || clean.split_whitespace().count() > 8
        || clean.chars().count() > 80
        || clean.contains('(')
        || clean.contains('（')
        || clean.ends_with(['.', '!', '?', ';', ',', '。', '！', '？', '；', '，'])
    {
        return false;
    }
    // Strip optional leading numeric section prefix like `5. References` or `5 References`.
    let without_num = {
        let mut rest = clean;
        let digits = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(0);
        if digits > 0 && rest[..digits].chars().any(|c| c.is_ascii_digit()) {
            let tail = &rest[digits..];
            if tail.starts_with(char::is_whitespace) {
                rest = tail.trim_start();
            }
        }
        rest
    };
    let norm = without_num
        .trim()
        .trim_end_matches([':', '：'])
        .trim()
        .to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "references"
            | "reference"
            | "bibliography"
            | "works cited"
            | "literature cited"
            | "references cited"
            | "reference list"
            | "references and notes"
            | "method references"
            | "methods references"
            | "参考文献"
    )
}

fn has_ref_year_or_bib_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for marker in [
        "[j]", "[m]", "[c]", "[d]", "[r]", "[s]", "[p]", "[n]", "[eb/ol]", "[j/ol]", "[m/ol]",
        "doi:", "doi.org/", "et al.",
    ] {
        if lower.contains(marker) {
            return true;
        }
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let b = &bytes[i..i + 4];
        let is_year_prefix =
            (b[0] == b'1' && (b[1] == b'8' || b[1] == b'9')) || (b[0] == b'2' && b[1] == b'0');
        if is_year_prefix && b[2].is_ascii_digit() && b[3].is_ascii_digit() {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if prev_ok && next_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_post_ref_back_matter_boundary(trimmed: &str, style: Option<&str>, para_xml: &str) -> bool {
    let clean = trimmed.trim_start_matches(['\u{FEFF}', '\u{200B}']).trim();
    if clean.is_empty() {
        return false;
    }
    if is_bib_section_heading(clean) {
        return false;
    }
    let (_, has_heading_outline) = para_ppr_flags(para_xml);
    let style_is_heading_or_title = style.is_some_and(|sid| {
        if crate::lint::is_reference_or_bibliography_style_name(sid) {
            return false;
        }
        let low = sid.trim().to_ascii_lowercase();
        crate::stats::infer_heading_level_from_name(sid).is_some()
            || matches!(low.as_str(), "title" | "subtitle" | "标题" | "副标题")
    });
    if has_heading_outline || style_is_heading_or_title {
        return true;
    }

    let low = clean.to_ascii_lowercase();
    if low == "abstract"
        || low == "english abstract"
        || low.starts_with("abstract:")
        || low.starts_with("abstract：")
        || low.starts_with("abstract—")
        || low.starts_with("abstract–")
        || low.starts_with("abstract-")
        || low == "key words"
        || low == "keywords"
        || low.starts_with("key words:")
        || low.starts_with("key words：")
        || low.starts_with("keywords:")
        || low.starts_with("keywords：")
        || low.starts_with("关键词:")
        || low.starts_with("关键词：")
        || low == "acknowledgements"
        || low == "acknowledgments"
        || low.starts_with("acknowledgements:")
        || low.starts_with("acknowledgments:")
        || low == "致谢"
        || low == "鸣谢"
        || low.starts_with("致谢:")
        || low.starts_with("致谢：")
        || low == "appendix"
        || low == "appendices"
        || low.starts_with("appendix ")
        || low.starts_with("appendix:")
        || low.starts_with("附录")
        || low.starts_with("supplementary ")
        || low.starts_with("supporting information")
        || low.starts_with("extended data")
        || low == "补充材料"
        || low == "附件"
        || low == "funding"
        || low.starts_with("funding:")
        || low.starts_with("author contributions")
        || low.starts_with("competing interests")
        || low.starts_with("data availability")
        || low.starts_with("基金项目")
        || low.starts_with("作者简介")
        || low.starts_with("通讯作者")
        || low.starts_with("通信作者")
    {
        return true;
    }

    // Author affiliation line like `(1. School of Sciences, Example University, City 100000)`
    let looks_like_affil_prefix = low.starts_with("(1.")
        || low.starts_with("（1.")
        || low.starts_with("(1 ")
        || low.starts_with("（1 ");
    if looks_like_affil_prefix && !has_ref_year_or_bib_marker(clean) {
        let affil_kw = [
            "university",
            "institute",
            "school",
            "college",
            "department",
            "laboratory",
            "academy",
            "center",
            "centre",
            "observatory",
            "hospital",
            "大学",
            "学院",
            "研究所",
            "实验室",
            "研究院",
            "中心",
        ];
        if affil_kw.iter().any(|kw| low.contains(kw)) {
            return true;
        }
    }

    false
}

fn is_parallel_latin_bib_entry(trimmed: &str, style: Option<&str>, para_xml: &str) -> bool {
    let clean = trimmed.trim_start_matches(['\u{FEFF}', '\u{200B}']).trim();
    if clean.is_empty()
        || starts_with_bib_number(clean)
        || para_ppr_flags(para_xml).0
        || is_bib_section_heading(clean)
        || is_post_ref_back_matter_boundary(clean, style, para_xml)
    {
        return false;
    }
    let latin_alpha = clean.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let cjk_chars = clean
        .chars()
        .filter(|&c| crate::stats::is_cjk_ideograph(c))
        .count();
    latin_alpha >= 10
        && latin_alpha > cjk_chars.saturating_mul(2)
        && (clean.contains('.') || has_ref_year_or_bib_marker(clean))
}

fn locate_bibliography_paragraphs(doc_xml: &str, index: &DocumentIndex) -> BTreeSet<usize> {
    let mut bib_paras: BTreeSet<usize> = BTreeSet::new();
    let bib_field_paras = crate::lint::collect_bibliography_field_para_indices(index);
    let bib_field_end_paras: BTreeSet<usize> = index
        .fields
        .iter()
        .filter(|f| crate::lint::is_bibliography_field_instr(&f.instr_text))
        .filter_map(|f| f.end_para_idx.or(f.para_idx))
        .collect();

    let mut in_plain_refs_section = false;
    let mut saw_numbered_in_plain = false;
    let mut prev_was_unnumbered_in_plain = false;
    let mut prev_bib_styled_was_numbered_cjk = false;

    for (pos, p) in index.paragraphs.iter().enumerate() {
        let p_xml = p.span.slice(doc_xml);
        let trimmed = p.final_text.trim();

        if bib_field_paras.contains(&p.index) {
            bib_paras.insert(p.index);
            prev_bib_styled_was_numbered_cjk = false;
            if bib_field_end_paras.contains(&p.index) {
                in_plain_refs_section = false;
            }
            continue;
        }

        let has_bib_style = p
            .style
            .as_deref()
            .is_some_and(crate::lint::is_reference_or_bibliography_style_name);
        if has_bib_style && !is_bib_section_heading(trimmed) {
            bib_paras.insert(p.index);
            prev_bib_styled_was_numbered_cjk = (starts_with_bib_number(trimmed)
                || para_ppr_flags(p_xml).0)
                && trimmed.chars().any(crate::stats::is_cjk_ideograph);
            continue;
        }

        if prev_bib_styled_was_numbered_cjk {
            prev_bib_styled_was_numbered_cjk = false;
            if is_parallel_latin_bib_entry(trimmed, p.style.as_deref(), p_xml) {
                bib_paras.insert(p.index);
                continue;
            }
        }

        if !p.in_table && !p.in_textbox {
            if is_bib_section_heading(trimmed) {
                in_plain_refs_section = true;
                saw_numbered_in_plain = false;
                prev_was_unnumbered_in_plain = false;
                continue;
            }
            if in_plain_refs_section {
                if trimmed.is_empty() {
                    continue;
                }
                if is_post_ref_back_matter_boundary(trimmed, p.style.as_deref(), p_xml) {
                    in_plain_refs_section = false;
                    continue;
                }
                let is_numbered = starts_with_bib_number(trimmed) || para_ppr_flags(p_xml).0;
                if !is_numbered && !has_ref_year_or_bib_marker(trimmed) {
                    let back_matter_ahead = index
                        .paragraphs
                        .iter()
                        .skip(pos + 1)
                        .filter(|np| !np.final_text.trim().is_empty())
                        .take(5)
                        .any(|np| {
                            is_post_ref_back_matter_boundary(
                                np.final_text.trim(),
                                np.style.as_deref(),
                                np.span.slice(doc_xml),
                            )
                        });
                    if back_matter_ahead || (saw_numbered_in_plain && prev_was_unnumbered_in_plain)
                    {
                        in_plain_refs_section = false;
                        continue;
                    }
                }
                bib_paras.insert(p.index);
                if is_numbered {
                    saw_numbered_in_plain = true;
                    prev_was_unnumbered_in_plain = false;
                } else {
                    prev_was_unnumbered_in_plain = true;
                }
            }
        }
    }

    bib_paras
}

fn keep_next_elem_is_enabled(raw: &str) -> bool {
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
        return parse_style_on_off(&e);
    }
    false
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BibPprPatchOutcome {
    keep_next_added: bool,
    first_line_cleared: bool,
    ppr_rpr_normalized: bool,
}

fn normalize_bib_para_ind(
    existing_ind: &str,
    hanging_twips: Option<u32>,
) -> (Option<String>, bool) {
    let mut attrs: BTreeMap<String, String> = BTreeMap::new();
    let mut has_stale_indent = false;
    let mut hanging_val: Option<String> = None;

    let mut reader = Reader::from_str(existing_ind);
    if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
        for attr in e.attributes().flatten() {
            let k = attr.key.as_ref().to_string();
            let v = decode_attr_lossy(&attr);
            match k.as_str() {
                "w:firstLine" | "w:firstLineChars" | "w:leftChars" | "w:hangingChars" => {
                    has_stale_indent = true;
                    continue;
                }
                "w:hanging" => {
                    hanging_val = Some(v.clone());
                }
                _ => {}
            }
            attrs.insert(k, v);
        }
    }

    let has_conflicting_hanging_zero = hanging_val.as_deref().map(str::trim) == Some("0");
    if let Some(tw) = hanging_twips.filter(|&tw| tw > 0) {
        if !has_stale_indent && !has_conflicting_hanging_zero {
            return (Some(existing_ind.to_string()), false);
        }
        let (new_ind, changed) = build_bib_ind_xml(Some(existing_ind), tw);
        return (Some(new_ind), changed);
    }

    if !has_stale_indent {
        return (Some(existing_ind.to_string()), false);
    }
    if attrs.is_empty() {
        return (None, true);
    }
    let rendered: Vec<String> = attrs
        .into_iter()
        .map(|(k, v)| format!(r#"{k}="{}""#, escape_xml_attr(&v)))
        .collect();
    (Some(format!("<w:ind {}/>", rendered.join(" "))), true)
}

fn rfonts_matches_opts(
    existing: Option<&str>,
    latin: Option<&str>,
    east_asia: Option<&str>,
) -> bool {
    if latin.is_none() && east_asia.is_none() {
        return true;
    }
    if let (Some(l), Some(ea)) = (latin, east_asia) {
        return rfonts_already_hardened(existing, l, ea);
    }
    let Some(raw) = existing else {
        return false;
    };
    let mut reader = Reader::from_str(raw);
    let (Ok(Event::Empty(e)) | Ok(Event::Start(e))) = reader.read_event() else {
        return false;
    };
    let mut ascii = None;
    let mut h_ansi = None;
    let mut cs = None;
    let mut ea_val = None;
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        if latin.is_some()
            && matches!(
                k,
                "w:asciiTheme" | "w:hAnsiTheme" | "w:cstheme" | "w:csTheme"
            )
        {
            return false;
        }
        if east_asia.is_some() && k == "w:eastAsiaTheme" {
            return false;
        }
        let val = decode_attr_lossy(&attr);
        match k {
            "w:ascii" => ascii = Some(val),
            "w:hAnsi" => h_ansi = Some(val),
            "w:cs" => cs = Some(val),
            "w:eastAsia" => ea_val = Some(val),
            _ => {}
        }
    }
    let latin_ok = latin.is_none_or(|l| {
        ascii.as_deref() == Some(l) && h_ansi.as_deref() == Some(l) && cs.as_deref() == Some(l)
    });
    let ea_ok = east_asia.is_none_or(|ea| ea_val.as_deref() == Some(ea));
    latin_ok && ea_ok
}

fn merge_rfonts_opts(
    existing: Option<&str>,
    latin: Option<&str>,
    east_asia: Option<&str>,
) -> String {
    if let (Some(l), Some(ea)) = (latin, east_asia) {
        return merge_rfonts_explicit(existing, l, ea);
    }
    let mut attrs: BTreeMap<String, String> = BTreeMap::new();
    if let Some(raw) = existing {
        let mut reader = Reader::from_str(raw);
        if let Ok(Event::Empty(e)) | Ok(Event::Start(e)) = reader.read_event() {
            for attr in e.attributes().flatten() {
                let k = attr.key.as_ref();
                if latin.is_some()
                    && matches!(
                        k,
                        "w:asciiTheme" | "w:hAnsiTheme" | "w:cstheme" | "w:csTheme"
                    )
                {
                    continue;
                }
                if east_asia.is_some() && k == "w:eastAsiaTheme" {
                    continue;
                }
                attrs.insert(k.to_string(), decode_attr_lossy(&attr));
            }
        }
    }
    if let Some(l) = latin {
        attrs.insert("w:ascii".to_string(), l.to_string());
        attrs.insert("w:hAnsi".to_string(), l.to_string());
        attrs.insert("w:cs".to_string(), l.to_string());
    }
    if let Some(ea) = east_asia {
        attrs.insert("w:eastAsia".to_string(), ea.to_string());
    }
    let rendered: Vec<String> = attrs
        .into_iter()
        .map(|(k, v)| format!(r#"{k}="{}""#, escape_xml_attr(&v)))
        .collect();
    format!("<w:rFonts {}/>", rendered.join(" "))
}

fn normalize_bib_ppr_rpr(
    existing_rpr: Option<&str>,
    opts: &BibParaHardeningOptions,
) -> Result<Option<String>, ReviewError> {
    let latin = opts
        .latin_font
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let east_asia = opts
        .east_asia_font
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(raw_rpr) = existing_rpr {
        let (rpr_open, mut rpr_children) = parse_raw_children(raw_rpr)?;
        let mut changed = false;

        if latin.is_some() || east_asia.is_some() {
            let existing_rfonts = rpr_children
                .iter()
                .find(|(n, _)| n == "w:rFonts")
                .map(|(_, r)| r.as_str());
            if !rfonts_matches_opts(existing_rfonts, latin, east_asia) {
                let new_rfonts = merge_rfonts_opts(existing_rfonts, latin, east_asia);
                upsert_ranked_child(&mut rpr_children, "w:rFonts", new_rfonts, rpr_rank);
                changed = true;
            }
        }

        if let Some(sz) = opts.font_size_half_pt {
            let existing_sz = rpr_children
                .iter()
                .find(|(n, _)| n == "w:sz")
                .map(|(_, r)| r.as_str());
            if !sz_elem_already_matches(existing_sz, sz) {
                upsert_ranked_child(
                    &mut rpr_children,
                    "w:sz",
                    format!(r#"<w:sz w:val="{sz}"/>"#),
                    rpr_rank,
                );
                changed = true;
            }
            let existing_sz_cs = rpr_children
                .iter()
                .find(|(n, _)| n == "w:szCs")
                .map(|(_, r)| r.as_str());
            if !sz_elem_already_matches(existing_sz_cs, sz) {
                upsert_ranked_child(
                    &mut rpr_children,
                    "w:szCs",
                    format!(r#"<w:szCs w:val="{sz}"/>"#),
                    rpr_rank,
                );
                changed = true;
            }
        }

        let already_sorted = rpr_children
            .windows(2)
            .all(|w| rpr_rank(&w[0].0) <= rpr_rank(&w[1].0));
        if !changed && already_sorted {
            return Ok(None);
        }
        ensure_sorted_by_rank(&mut rpr_children, rpr_rank);
        let inner: String = rpr_children.into_iter().map(|(_, r)| r).collect();
        let new_rpr = format!("{rpr_open}{inner}</w:rPr>");
        if new_rpr == raw_rpr {
            Ok(None)
        } else {
            Ok(Some(new_rpr))
        }
    } else if let Some(sz) = opts.font_size_half_pt {
        let mut inner = String::new();
        if latin.is_some() || east_asia.is_some() {
            inner.push_str(&merge_rfonts_opts(None, latin, east_asia));
        }
        inner.push_str(&format!(r#"<w:sz w:val="{sz}"/><w:szCs w:val="{sz}"/>"#));
        Ok(Some(format!("<w:rPr>{inner}</w:rPr>")))
    } else {
        Ok(None)
    }
}

fn patch_bib_para_ppr(
    doc_xml: &str,
    para_xml: &str,
    para_base: usize,
    need_keep_next: bool,
    opts: &BibParaHardeningOptions,
    patches: &mut PatchSet,
) -> Result<BibPprPatchOutcome, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut p_depth = 0usize;
    let mut p_open_end: Option<usize> = None;
    let mut p_is_empty = false;
    let mut ppr_depth = 0usize;
    let mut ppr_start: Option<usize> = None;
    let mut ppr_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.name().as_ref() {
                "w:p" => {
                    if p_depth == 0 {
                        p_open_end = Some(para_base + ev_end);
                    }
                    p_depth += 1;
                }
                "w:pPr" if p_depth == 1 && ppr_span.is_none() => {
                    if ppr_depth == 0 {
                        ppr_start = Some(para_base + ev_start);
                    }
                    ppr_depth += 1;
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                "w:p" if p_depth == 0 => {
                    p_is_empty = true;
                    break;
                }
                "w:pPr" if p_depth == 1 && ppr_depth == 0 && ppr_span.is_none() => {
                    ppr_span = Some(ByteSpan {
                        start: para_base + ev_start,
                        end: para_base + ev_end,
                    });
                    break;
                }
                _ => {}
            },
            Event::End(ref e) => match e.name().as_ref() {
                "w:pPr" if p_depth == 1 && ppr_depth > 0 => {
                    ppr_depth -= 1;
                    if ppr_depth == 0 {
                        if let Some(st) = ppr_start.take() {
                            ppr_span = Some(ByteSpan {
                                start: st,
                                end: para_base + ev_end,
                            });
                        }
                        break;
                    }
                }
                "w:p" => {
                    p_depth = p_depth.saturating_sub(1);
                }
                _ => {}
            },
            _ => {}
        }
    }

    if p_is_empty {
        return Ok(BibPprPatchOutcome::default());
    }

    let (existing_ppr_opt, ppr_open, mut ppr_children) = if let Some(sp) = ppr_span {
        let existing_ppr = sp.slice(doc_xml);
        let (open, children) = parse_raw_children(existing_ppr)?;
        (Some((sp, existing_ppr)), open, children)
    } else {
        (None, "<w:pPr>".to_string(), Vec::new())
    };

    let mut outcome = BibPprPatchOutcome::default();

    if need_keep_next {
        let already_enabled = ppr_children
            .iter()
            .find(|(n, _)| n == "w:keepNext")
            .is_some_and(|(_, raw_kn)| keep_next_elem_is_enabled(raw_kn));
        if !already_enabled {
            upsert_ranked_child(
                &mut ppr_children,
                "w:keepNext",
                "<w:keepNext/>".to_string(),
                ppr_rank,
            );
            outcome.keep_next_added = true;
        }
    }

    if opts.clear_first_line_indent
        && let Some(existing_ind) = ppr_children
            .iter()
            .find(|(n, _)| n == "w:ind")
            .map(|(_, r)| r.as_str())
    {
        let (new_ind_opt, ind_changed) = normalize_bib_para_ind(existing_ind, opts.hanging_twips);
        if ind_changed {
            match new_ind_opt {
                Some(new_ind) => {
                    upsert_ranked_child(&mut ppr_children, "w:ind", new_ind, ppr_rank);
                }
                None => {
                    ppr_children.retain(|(n, _)| n != "w:ind");
                }
            }
            outcome.first_line_cleared = true;
        }
    }

    if opts.normalize_ppr_rpr {
        let existing_rpr = ppr_children
            .iter()
            .find(|(n, _)| n == "w:rPr")
            .map(|(_, r)| r.as_str());
        if let Some(new_rpr) = normalize_bib_ppr_rpr(existing_rpr, opts)? {
            upsert_ranked_child(&mut ppr_children, "w:rPr", new_rpr, ppr_rank);
            outcome.ppr_rpr_normalized = true;
        }
    }

    let any_change =
        outcome.keep_next_added || outcome.first_line_cleared || outcome.ppr_rpr_normalized;
    if !any_change {
        return Ok(BibPprPatchOutcome::default());
    }

    ensure_sorted_by_rank(&mut ppr_children, ppr_rank);
    let inner: String = ppr_children.into_iter().map(|(_, r)| r).collect();
    if let Some((sp, existing_ppr)) = existing_ppr_opt {
        let new_ppr = if inner.is_empty() {
            String::new()
        } else {
            format!("{ppr_open}{inner}</w:pPr>")
        };
        if new_ppr != existing_ppr {
            patches.replace(sp, new_ppr);
            return Ok(outcome);
        }
    } else if !inner.is_empty()
        && let Some(open_end) = p_open_end
    {
        patches.insert_at(open_end, format!("{ppr_open}{inner}</w:pPr>"));
        return Ok(outcome);
    }

    Ok(BibPprPatchOutcome::default())
}

fn patch_run_rpr_font_size(existing_rpr: &str, sz: u32) -> Result<String, ReviewError> {
    let (rpr_open, mut rpr_children) = parse_raw_children(existing_rpr)?;
    let existing_sz = rpr_children
        .iter()
        .find(|(n, _)| n == "w:sz")
        .map(|(_, r)| r.as_str());
    let mut changed = false;
    if !sz_elem_already_matches(existing_sz, sz) {
        upsert_ranked_child(
            &mut rpr_children,
            "w:sz",
            format!(r#"<w:sz w:val="{sz}"/>"#),
            rpr_rank,
        );
        changed = true;
    }
    let existing_sz_cs = rpr_children
        .iter()
        .find(|(n, _)| n == "w:szCs")
        .map(|(_, r)| r.as_str());
    if !sz_elem_already_matches(existing_sz_cs, sz) {
        upsert_ranked_child(
            &mut rpr_children,
            "w:szCs",
            format!(r#"<w:szCs w:val="{sz}"/>"#),
            rpr_rank,
        );
        changed = true;
    }
    if !changed {
        return Ok(existing_rpr.to_string());
    }
    ensure_sorted_by_rank(&mut rpr_children, rpr_rank);
    let inner: String = rpr_children.into_iter().map(|(_, r)| r).collect();
    Ok(format!("{rpr_open}{inner}</w:rPr>"))
}

fn patch_para_runs_font_size(
    doc_xml: &str,
    para_xml: &str,
    para_base: usize,
    sz: u32,
    field_code_zones: &[(usize, usize)],
    patches: &mut PatchSet,
) -> Result<usize, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut math_depth = 0usize;
    let mut del_depth = 0usize;
    let mut ruby_depth = 0usize;
    let mut run_depth = 0usize;
    let mut resized = 0usize;

    struct RunScan {
        run_start: usize,
        open_tag_end: usize,
        rpr_depth: usize,
        rpr_start: Option<usize>,
        rpr_span: Option<ByteSpan>,
        has_wt: bool,
        has_fld_or_instr: bool,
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
                    "w:pPr" if p_depth == 1 => ppr_depth += 1,
                    "m:oMath" | "m:oMathPara" => math_depth += 1,
                    "w:del" | "w:moveFrom" if p_depth == 1 && ppr_depth == 0 => del_depth += 1,
                    "w:ruby"
                        if p_depth == 1 && ppr_depth == 0 && math_depth == 0 && del_depth == 0 =>
                    {
                        ruby_depth += 1;
                    }
                    "w:r"
                        if p_depth == 1
                            && ppr_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && ruby_depth == 0 =>
                    {
                        if run_depth == 0 {
                            cur_run = Some(RunScan {
                                run_start: para_base + ev_start,
                                open_tag_end: para_base + ev_end,
                                rpr_depth: 0,
                                rpr_start: None,
                                rpr_span: None,
                                has_wt: false,
                                has_fld_or_instr: false,
                            });
                        }
                        run_depth += 1;
                    }
                    "w:rPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && ruby_depth == 0
                            && run_depth == 1 =>
                    {
                        if let Some(r) = cur_run.as_mut() {
                            if r.rpr_depth == 0 && r.rpr_span.is_none() {
                                r.rpr_start = Some(para_base + ev_start);
                            }
                            r.rpr_depth += 1;
                        }
                    }
                    "w:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && ruby_depth == 0
                            && run_depth == 1 =>
                    {
                        if let Some(r) = cur_run.as_mut() {
                            r.has_wt = true;
                        }
                    }
                    "w:fldChar" | "w:instrText" | "w:delInstrText" | "w:drawing"
                        if p_depth == 1
                            && ppr_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && ruby_depth == 0
                            && run_depth == 1 =>
                    {
                        if let Some(r) = cur_run.as_mut() {
                            r.has_fld_or_instr = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                if p_depth == 1
                    && ppr_depth == 0
                    && math_depth == 0
                    && del_depth == 0
                    && ruby_depth == 0
                    && run_depth == 1
                {
                    match e.name().as_ref() {
                        "w:rPr" => {
                            if let Some(r) = cur_run.as_mut()
                                && r.rpr_depth == 0
                                && r.rpr_span.is_none()
                            {
                                r.rpr_span = Some(ByteSpan {
                                    start: para_base + ev_start,
                                    end: para_base + ev_end,
                                });
                            }
                        }
                        "w:t" => {
                            if let Some(r) = cur_run.as_mut() {
                                r.has_wt = true;
                            }
                        }
                        "w:fldChar" | "w:instrText" | "w:delInstrText" | "w:drawing" => {
                            if let Some(r) = cur_run.as_mut() {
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
                    "w:pPr" if p_depth == 1 => ppr_depth = ppr_depth.saturating_sub(1),
                    "m:oMath" | "m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                    "w:del" | "w:moveFrom" if p_depth == 1 && ppr_depth == 0 => {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:ruby"
                        if p_depth == 1 && ppr_depth == 0 && math_depth == 0 && del_depth == 0 =>
                    {
                        ruby_depth = ruby_depth.saturating_sub(1);
                    }
                    "w:rPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && ruby_depth == 0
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
                                    end: para_base + ev_end,
                                });
                            }
                        }
                    }
                    "w:r"
                        if p_depth == 1
                            && ppr_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && ruby_depth == 0
                            && run_depth > 0 =>
                    {
                        run_depth -= 1;
                        if run_depth == 0
                            && let Some(r) = cur_run.take()
                        {
                            let in_field_code = field_code_zones
                                .iter()
                                .any(|&(s, end)| r.run_start >= s && r.run_start < end);
                            if !r.has_fld_or_instr && r.has_wt && !in_field_code {
                                if let Some(sp) = r.rpr_span {
                                    let existing_rpr = sp.slice(doc_xml);
                                    let new_rpr = patch_run_rpr_font_size(existing_rpr, sz)?;
                                    if new_rpr != existing_rpr {
                                        patches.replace(sp, new_rpr);
                                        resized += 1;
                                    }
                                } else {
                                    patches.insert_at(
                                        r.open_tag_end,
                                        format!(
                                            r#"<w:rPr><w:sz w:val="{sz}"/><w:szCs w:val="{sz}"/></w:rPr>"#
                                        ),
                                    );
                                    resized += 1;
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

    Ok(resized)
}

/// Surgically hardens bibliography paragraphs in `word/document.xml` via [`PatchSet`]:
/// - When `opts.keep_next_bilingual` is `true`, inserts `<w:keepNext/>` in strict `CT_PPr`
///   order on numbered CJK entries whose immediately following paragraph is an unnumbered
///   parallel Latin/English entry (excluding post-reference back matter).
/// - When `opts.font_size_half_pt` is `Some(sz)`, synchronizes `<w:sz w:val="{sz}"/>` and
///   `<w:szCs w:val="{sz}"/>` in strict `CT_RPr` order onto all non-field-code display text
///   runs inside bibliography paragraphs.
///
/// Zero-touch idempotent when all targeted paragraphs and runs already match.
pub fn harden_bibliography_paragraphs_with_opts(
    doc_xml: &str,
    opts: &BibParaHardeningOptions,
) -> Result<(String, BibParaHardeningReport), ReviewError> {
    if let Some(sz) = opts.font_size_half_pt {
        validate_font_size_half_pt(sz)?;
    }

    if opts.font_size_half_pt.is_none()
        && !opts.keep_next_bilingual
        && !opts.clear_first_line_indent
        && !opts.normalize_ppr_rpr
    {
        return Ok((
            doc_xml.to_string(),
            BibParaHardeningReport {
                font_size_half_pt: None,
                keep_next_bilingual: false,
                dry_run: opts.dry_run,
                ..Default::default()
            },
        ));
    }

    let index = DocumentIndex::parse(doc_xml)?;
    let bib_paras = locate_bibliography_paragraphs(doc_xml, &index);
    let field_code_zones: Vec<(usize, usize)> = index
        .fields
        .iter()
        .map(|f| {
            let start = f.begin_run_span.start;
            let end = f.separate_run_span.map_or(f.full_span.end, |s| s.end);
            (start, end)
        })
        .collect();

    let mut patches = PatchSet::new();
    let mut keep_next_para_indices = Vec::new();
    let mut runs_resized = 0usize;
    let mut paras_resized = 0usize;
    let mut first_line_cleared = 0usize;
    let mut ppr_rpr_normalized = 0usize;

    for &p_idx in &bib_paras {
        let p = &index.paragraphs[p_idx];
        let p_xml = p.span.slice(doc_xml);
        let trimmed = p.final_text.trim();

        let need_keep_next = if opts.keep_next_bilingual {
            let is_numbered_cjk = (starts_with_bib_number(trimmed) || para_ppr_flags(p_xml).0)
                && trimmed.chars().any(crate::stats::is_cjk_ideograph);
            is_numbered_cjk
                && index.paragraphs.get(p_idx + 1).is_some_and(|next_p| {
                    next_p.in_table == p.in_table
                        && next_p.in_textbox == p.in_textbox
                        && bib_paras.contains(&next_p.index)
                        && is_parallel_latin_bib_entry(
                            next_p.final_text.trim(),
                            next_p.style.as_deref(),
                            next_p.span.slice(doc_xml),
                        )
                })
        } else {
            false
        };

        if need_keep_next || opts.clear_first_line_indent || opts.normalize_ppr_rpr {
            let outcome = patch_bib_para_ppr(
                doc_xml,
                p_xml,
                p.span.start,
                need_keep_next,
                opts,
                &mut patches,
            )?;
            if outcome.keep_next_added {
                keep_next_para_indices.push(p_idx);
            }
            if outcome.first_line_cleared {
                first_line_cleared += 1;
            }
            if outcome.ppr_rpr_normalized {
                ppr_rpr_normalized += 1;
            }
        }

        if let Some(sz) = opts.font_size_half_pt {
            let resized_in_para = patch_para_runs_font_size(
                doc_xml,
                p_xml,
                p.span.start,
                sz,
                &field_code_zones,
                &mut patches,
            )?;
            if resized_in_para > 0 {
                runs_resized += resized_in_para;
                paras_resized += 1;
            }
        }
    }

    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        let out = patches.apply(doc_xml)?;
        verify_well_formed_xml(&out)?;
        out
    };

    Ok((
        updated,
        BibParaHardeningReport {
            bib_paragraphs_scanned: bib_paras.len(),
            keep_next_added: keep_next_para_indices.len(),
            keep_next_para_indices,
            runs_resized,
            paras_resized,
            first_line_cleared,
            ppr_rpr_normalized,
            font_size_half_pt: opts.font_size_half_pt,
            keep_next_bilingual: opts.keep_next_bilingual,
            dry_run: opts.dry_run,
        },
    ))
}

/// Convenience entry point for [`harden_bibliography_paragraphs_with_opts`] with `dry_run: false`.
pub fn harden_bibliography_paragraphs(
    doc_xml: &str,
    font_size_half_pt: Option<u32>,
    keep_next_bilingual: bool,
) -> Result<(String, BibParaHardeningReport), ReviewError> {
    harden_bibliography_paragraphs_with_opts(
        doc_xml,
        &BibParaHardeningOptions {
            font_size_half_pt,
            keep_next_bilingual,
            dry_run: false,
            ..Default::default()
        },
    )
}

/// Resolved style metadata extracted from `<w:docDefaults>` and `<w:style>` entries in `word/styles.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StyleRuntimeInfo {
    pub style_id: String,
    pub style_type: String,
    pub is_default: bool,
    pub name: Option<String>,
    pub based_on: Option<String>,
    pub outline_lvl: Option<u8>,
    pub snap_to_grid: Option<bool>,
    pub num_id: Option<u64>,
    pub ilvl: Option<u8>,
    pub font_ascii: Option<String>,
    pub font_east_asia: Option<String>,
    pub size_half_pt: Option<u32>,
    pub color: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub caps: Option<bool>,
}

/// Parsed `<w:docDefaults>` and `<w:style>` table supporting `w:basedOn` resolution.
#[derive(Debug, Clone, Default)]
pub struct StylesRuntimeCatalog {
    pub defaults: StyleRuntimeInfo,
    pub styles: BTreeMap<String, StyleRuntimeInfo>,
    pub default_paragraph_style_id: Option<String>,
}

fn parse_style_on_off(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match wordx_span::attr_value_strict(e, "w:val") {
        None => true,
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ),
    }
}

#[derive(Default)]
pub(crate) struct StylesRuntimeCatalogScanner {
    cat: StylesRuntimeCatalog,
    fallback_depth: usize,
    pr_change_depth: usize,
    in_doc_defaults: bool,
    in_ppr_default: bool,
    in_rpr_default: bool,
    default_ppr: bool,
    default_rpr: bool,
    in_style: bool,
    style_depth: usize,
    cur_style: StyleRuntimeInfo,
    in_style_ppr: bool,
    in_style_numpr: bool,
    in_style_rpr: bool,
}

impl StylesRuntimeCatalogScanner {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn record_rpr_elem(
        name: &str,
        e: &quick_xml::events::BytesStart<'_>,
        target: &mut StyleRuntimeInfo,
    ) {
        match name {
            "w:rFonts" => {
                if let Some(f) = wordx_span::attr_value_strict(e, "w:ascii")
                    .or_else(|| wordx_span::attr_value_strict(e, "w:hAnsi"))
                {
                    let t = f.trim();
                    if !t.is_empty() {
                        target.font_ascii = Some(t.to_string());
                    }
                }
                if let Some(ea) = wordx_span::attr_value_strict(e, "w:eastAsia") {
                    let t = ea.trim();
                    if !t.is_empty() {
                        target.font_east_asia = Some(t.to_string());
                    }
                }
            }
            "w:sz" => {
                if let Some(hp) = wordx_span::attr_value_strict(e, "w:val")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                {
                    target.size_half_pt = Some(hp);
                }
            }
            "w:color" => {
                if let Some(c) = wordx_span::attr_value_strict(e, "w:val") {
                    let t = c.trim();
                    if !t.is_empty() && !t.eq_ignore_ascii_case("auto") {
                        target.color = Some(t.trim_start_matches('#').to_ascii_uppercase());
                    }
                }
            }
            "w:b" => target.bold = Some(parse_style_on_off(e)),
            "w:i" => target.italic = Some(parse_style_on_off(e)),
            "w:caps" => target.caps = Some(parse_style_on_off(e)),
            _ => {}
        }
    }

    fn record_ppr_elem(
        name: &str,
        e: &quick_xml::events::BytesStart<'_>,
        in_numpr: bool,
        target: &mut StyleRuntimeInfo,
    ) {
        match name {
            "w:outlineLvl" => {
                if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                    .and_then(|s| s.trim().parse::<u8>().ok())
                {
                    target.outline_lvl = Some(v);
                }
            }
            "w:snapToGrid" => target.snap_to_grid = Some(parse_style_on_off(e)),
            "w:numId" if in_numpr => {
                if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                    .and_then(|s| s.trim().parse::<u64>().ok())
                {
                    target.num_id = Some(v);
                }
            }
            "w:ilvl" if in_numpr => {
                if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                    .and_then(|s| s.trim().parse::<u8>().ok())
                {
                    target.ilvl = Some(v);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn on_event(&mut self, ev: &Event<'_>) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                if matches!(qn.as_ref(), "w:pPrChange" | "w:rPrChange") {
                    self.pr_change_depth += 1;
                    if self.in_style {
                        self.style_depth += 1;
                    }
                    return;
                }
                if self.pr_change_depth > 0 {
                    if self.in_style {
                        self.style_depth += 1;
                    }
                    return;
                }
                if qn.as_ref() == "w:docDefaults" {
                    self.in_doc_defaults = true;
                } else if self.in_doc_defaults {
                    match qn.as_ref() {
                        "w:pPrDefault" => self.in_ppr_default = true,
                        "w:rPrDefault" => self.in_rpr_default = true,
                        "w:pPr" if self.in_ppr_default => self.default_ppr = true,
                        "w:rPr" if self.in_rpr_default => self.default_rpr = true,
                        _ if self.default_rpr => {
                            Self::record_rpr_elem(qn.as_ref(), e, &mut self.cat.defaults);
                        }
                        _ if self.default_ppr => {
                            Self::record_ppr_elem(qn.as_ref(), e, false, &mut self.cat.defaults);
                        }
                        _ => {}
                    }
                } else if qn.as_ref() == "w:style" && !self.in_style {
                    self.in_style = true;
                    self.style_depth = 1;
                    self.cur_style = StyleRuntimeInfo {
                        style_id: wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default(),
                        style_type: wordx_span::attr_value_strict(e, "w:type").unwrap_or_default(),
                        is_default: wordx_span::attr_value_strict(e, "w:default")
                            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
                        ..Default::default()
                    };
                    self.in_style_ppr = false;
                    self.in_style_numpr = false;
                    self.in_style_rpr = false;
                } else if self.in_style {
                    self.style_depth += 1;
                    if self.style_depth == 2 {
                        match qn.as_ref() {
                            "w:name" => {
                                self.cur_style.name = wordx_span::attr_value_strict(e, "w:val")
                            }
                            "w:basedOn" => {
                                self.cur_style.based_on = wordx_span::attr_value_strict(e, "w:val")
                            }
                            "w:pPr" => self.in_style_ppr = true,
                            "w:rPr" => self.in_style_rpr = true,
                            _ => {}
                        }
                    } else if self.in_style_ppr {
                        if self.style_depth == 3 && qn.as_ref() == "w:numPr" {
                            self.in_style_numpr = true;
                        } else if self.style_depth == 3 || self.in_style_numpr {
                            Self::record_ppr_elem(
                                qn.as_ref(),
                                e,
                                self.in_style_numpr,
                                &mut self.cur_style,
                            );
                        }
                    } else if self.in_style_rpr && self.style_depth == 3 {
                        Self::record_rpr_elem(qn.as_ref(), e, &mut self.cur_style);
                    }
                }
            }
            Event::Empty(e) => {
                if self.fallback_depth > 0 || self.pr_change_depth > 0 {
                    return;
                }
                let qn = e.name();
                if self.in_doc_defaults {
                    if self.default_rpr {
                        Self::record_rpr_elem(qn.as_ref(), e, &mut self.cat.defaults);
                    } else if self.default_ppr {
                        Self::record_ppr_elem(qn.as_ref(), e, false, &mut self.cat.defaults);
                    }
                } else if qn.as_ref() == "w:style" && !self.in_style {
                    let info = StyleRuntimeInfo {
                        style_id: wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default(),
                        style_type: wordx_span::attr_value_strict(e, "w:type").unwrap_or_default(),
                        is_default: wordx_span::attr_value_strict(e, "w:default")
                            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
                        ..Default::default()
                    };
                    if !info.style_id.is_empty() {
                        if info.is_default
                            && info.style_type == "paragraph"
                            && self.cat.default_paragraph_style_id.is_none()
                        {
                            self.cat.default_paragraph_style_id = Some(info.style_id.clone());
                        }
                        self.cat.styles.insert(info.style_id.clone(), info);
                    }
                } else if self.in_style {
                    if self.style_depth == 1 {
                        match qn.as_ref() {
                            "w:name" => {
                                self.cur_style.name = wordx_span::attr_value_strict(e, "w:val")
                            }
                            "w:basedOn" => {
                                self.cur_style.based_on = wordx_span::attr_value_strict(e, "w:val")
                            }
                            _ => {}
                        }
                    } else if self.in_style_ppr && (self.style_depth == 2 || self.in_style_numpr) {
                        Self::record_ppr_elem(
                            qn.as_ref(),
                            e,
                            self.in_style_numpr,
                            &mut self.cur_style,
                        );
                    } else if self.in_style_rpr && self.style_depth == 2 {
                        Self::record_rpr_elem(qn.as_ref(), e, &mut self.cur_style);
                    }
                }
            }
            Event::End(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                if matches!(qn.as_ref(), "w:pPrChange" | "w:rPrChange") {
                    self.pr_change_depth = self.pr_change_depth.saturating_sub(1);
                    if self.in_style {
                        self.style_depth = self.style_depth.saturating_sub(1);
                    }
                    return;
                }
                if self.pr_change_depth > 0 {
                    if self.in_style {
                        self.style_depth = self.style_depth.saturating_sub(1);
                    }
                    return;
                }
                if self.in_doc_defaults {
                    match qn.as_ref() {
                        "w:pPr" => self.default_ppr = false,
                        "w:rPr" => self.default_rpr = false,
                        "w:pPrDefault" => self.in_ppr_default = false,
                        "w:rPrDefault" => self.in_rpr_default = false,
                        "w:docDefaults" => self.in_doc_defaults = false,
                        _ => {}
                    }
                } else if self.in_style {
                    match qn.as_ref() {
                        "w:numPr" if self.in_style_numpr => self.in_style_numpr = false,
                        "w:pPr" if self.style_depth == 2 => {
                            self.in_style_ppr = false;
                            self.in_style_numpr = false;
                        }
                        "w:rPr" if self.style_depth == 2 => self.in_style_rpr = false,
                        _ => {}
                    }
                    self.style_depth = self.style_depth.saturating_sub(1);
                    if self.style_depth == 0 {
                        self.in_style = false;
                        if !self.cur_style.style_id.is_empty() {
                            if self.cur_style.is_default
                                && self.cur_style.style_type == "paragraph"
                                && self.cat.default_paragraph_style_id.is_none()
                            {
                                self.cat.default_paragraph_style_id =
                                    Some(self.cur_style.style_id.clone());
                            }
                            self.cat.styles.insert(
                                self.cur_style.style_id.clone(),
                                std::mem::take(&mut self.cur_style),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(self) -> StylesRuntimeCatalog {
        self.cat
    }
}

/// Parses `<w:docDefaults>` and `<w:style>` properties from `word/styles.xml`.
pub fn parse_styles_runtime_catalog(styles_xml: &str) -> Result<StylesRuntimeCatalog, ReviewError> {
    crate::lint::record_styles_xml_scan();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);
    let mut scanner = StylesRuntimeCatalogScanner::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            Ok(ev) => scanner.on_event(&ev),
        }
    }

    Ok(scanner.finish())
}

impl StylesRuntimeCatalog {
    /// Resolves effective properties for `style_id` across its `w:basedOn` chain and `w:docDefaults`.
    pub fn resolve(&self, style_id: &str) -> StyleRuntimeInfo {
        let mut out = StyleRuntimeInfo {
            style_id: style_id.to_string(),
            ..Default::default()
        };
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut cur = Some(style_id);

        for _ in 0..32 {
            let Some(sid) = cur else {
                break;
            };
            if !visited.insert(sid) {
                break;
            }
            let Some(node) = self.styles.get(sid) else {
                break;
            };
            if out.style_type.is_empty() && !node.style_type.is_empty() {
                out.style_type = node.style_type.clone();
            }
            if out.name.is_none() {
                out.name = node.name.clone();
            }
            if out.based_on.is_none() {
                out.based_on = node.based_on.clone();
            }
            if out.outline_lvl.is_none() {
                out.outline_lvl = node.outline_lvl;
            }
            if out.snap_to_grid.is_none() {
                out.snap_to_grid = node.snap_to_grid;
            }
            if out.num_id.is_none() {
                out.num_id = node.num_id;
                if out.ilvl.is_none() {
                    out.ilvl = node.ilvl;
                }
            } else if out.ilvl.is_none() {
                out.ilvl = node.ilvl;
            }
            if out.font_ascii.is_none() {
                out.font_ascii = node.font_ascii.clone();
            }
            if out.font_east_asia.is_none() {
                out.font_east_asia = node.font_east_asia.clone();
            }
            if out.size_half_pt.is_none() {
                out.size_half_pt = node.size_half_pt;
            }
            if out.color.is_none() {
                out.color = node.color.clone();
            }
            if out.bold.is_none() {
                out.bold = node.bold;
            }
            if out.italic.is_none() {
                out.italic = node.italic;
            }
            if out.caps.is_none() {
                out.caps = node.caps;
            }
            cur = node.based_on.as_deref();
        }

        if out.snap_to_grid.is_none() {
            out.snap_to_grid = self.defaults.snap_to_grid;
        }
        if out.font_ascii.is_none() {
            out.font_ascii = self.defaults.font_ascii.clone();
        }
        if out.font_east_asia.is_none() {
            out.font_east_asia = self.defaults.font_east_asia.clone();
        }
        if out.size_half_pt.is_none() {
            out.size_half_pt = self.defaults.size_half_pt;
        }
        if out.color.is_none() {
            out.color = self.defaults.color.clone();
        }
        if out.bold.is_none() {
            out.bold = self.defaults.bold;
        }
        if out.italic.is_none() {
            out.italic = self.defaults.italic;
        }
        if out.caps.is_none() {
            out.caps = self.defaults.caps;
        }
        out
    }

    /// Returns true if `style_id` (or its `w:basedOn` chain / style name) represents a heading style.
    pub fn is_heading_style(&self, style_id: &str) -> bool {
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut cur = Some(style_id);
        for _ in 0..32 {
            let Some(sid) = cur else {
                break;
            };
            if !visited.insert(sid) {
                break;
            }
            if let Some(node) = self.styles.get(sid) {
                if let Some(lvl) = node.outline_lvl {
                    return lvl <= 8;
                }
                if crate::stats::infer_heading_level_from_name(sid).is_some()
                    || node
                        .name
                        .as_deref()
                        .and_then(crate::stats::infer_heading_level_from_name)
                        .is_some()
                {
                    return true;
                }
                cur = node.based_on.as_deref();
            } else {
                return crate::stats::infer_heading_level_from_name(sid).is_some();
            }
        }
        false
    }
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

        assert_eq!(
            resolve_style_id(SAMPLE_STYLES, "正文").as_deref(),
            Some("a")
        );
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

        let extended_styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading5"><w:name w:val="heading 5"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading9"><w:name w:val="heading 9"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC6"><w:name w:val="toc 6"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="H7CN"><w:name w:val="標題 7"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="BibTC"><w:name w:val="參考文獻"/></w:style>"#,
            r#"</w:styles>"#,
        );
        assert_eq!(
            resolve_style_id(extended_styles, "标题 5").as_deref(),
            Some("Heading5")
        );
        assert_eq!(
            resolve_style_id(extended_styles, "標題 9").as_deref(),
            Some("Heading9")
        );
        assert_eq!(
            resolve_style_id(extended_styles, "目录 6").as_deref(),
            Some("TOC6")
        );
        assert_eq!(
            resolve_style_id(extended_styles, "Heading 7").as_deref(),
            Some("H7CN")
        );
        assert_eq!(
            resolve_style_id(extended_styles, "Bibliography").as_deref(),
            Some("BibTC")
        );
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

        let d3 =
            insert_toc_field(&d2, &ParaSelector::Index(0), TocKind::Toc, Some("Contents")).unwrap();
        let d4 = insert_toc_field(&d3, &ParaSelector::Index(0), TocKind::Tof, None).unwrap();
        let d5 = insert_toc_field(&d4, &ParaSelector::Index(0), TocKind::Lot, None).unwrap();
        assert!(d5.contains(r#"TOC \o "1-3" \h \z \u"#));
        assert!(d5.contains(r#"TOC \h \z \c "Figure""#));
        assert!(d5.contains(r#"TOC \h \z \c "Table""#));
        assert!(d5.contains(r#"w:dirty="true""#));
    }

    #[test]
    fn clear_direct_formatting_for_indices_matches_segmented_clear_across_tables() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:b/><w:color w:val="FF0000"/></w:rPr><w:t>Body 0</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:rPr><w:i/><w:color w:val="00FF00"/></w:rPr><w:t>Table 1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:rPr><w:b/><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>Body 2</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:rPr><w:u w:val="single"/></w:rPr><w:t>Table 3</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Body 4</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let body_indices = [0usize, 2, 4];

        let scoped = clear_direct_formatting_for_indices(doc, &idx, &body_indices).unwrap();

        let mut segmented = doc.to_string();
        for &p in &body_indices {
            segmented = clear_direct_formatting(&segmented, p, p + 1).unwrap();
        }

        assert_eq!(scoped, segmented);
        // Body paragraphs cleared while preserving vertAlign; table paragraphs untouched.
        assert!(!scoped.contains("FF0000"));
        assert!(!scoped.contains(r#"<w:sz w:val="28"/>"#));
        assert!(scoped.contains(r#"<w:rPr><w:vertAlign w:val="superscript"/></w:rPr>"#));
        assert!(scoped.contains(r#"<w:rPr><w:i/><w:color w:val="00FF00"/></w:rPr>"#));
        assert!(scoped.contains(r#"<w:rPr><w:u w:val="single"/></w:rPr>"#));
    }

    #[test]
    fn clear_direct_formatting_for_indices_protects_multipar_fields_and_isolates_textboxes() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wpg="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
            // p0: opens multi-paragraph complex TOC field in body
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> TOC \o "1-3" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p>"#,
            // p1: body paragraph inside multi-paragraph TOC field, plus an embedded textbox paragraph (p2)
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>TOC entry</w:t></w:r><w:r><w:drawing><wps:txbx><w:txbxContent><w:p><w:r><w:rPr><w:color w:val="AA0000"/></w:rPr><w:t>Textbox body</w:t></w:r></w:p></w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#,
            // p3: closes multi-paragraph TOC field, followed by an unprotected trailing run
            r#"<w:p><w:r><w:rPr><w:i/></w:rPr><w:t>TOC tail</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:rPr><w:color w:val="0000FF"/></w:rPr><w:t>After TOC</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 4);
        assert!(idx.paragraphs[2].in_textbox);

        // Target body TOC entry (p1), textbox paragraph (p2), and closing paragraph (p3).
        let cleared = clear_direct_formatting_for_indices(doc, &idx, &[1, 2, 3]).unwrap();
        verify_well_formed_xml(&cleared).unwrap();

        // Multi-paragraph field runs in body stay protected.
        assert!(cleared.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t>TOC entry</w:t></w:r>"#));
        assert!(cleared.contains(r#"<w:r><w:rPr><w:i/></w:rPr><w:t>TOC tail</w:t></w:r>"#));
        // Textbox paragraph is isolated from the body multi-paragraph field, so its direct color is cleared.
        assert!(!cleared.contains("AA0000"));
        assert!(cleared.contains(r#"<w:r><w:t>Textbox body</w:t></w:r>"#));
        // Trailing run after fldChar end is outside full_span and gets cleared.
        assert!(!cleared.contains("0000FF"));
        assert!(cleared.contains(r#"<w:r><w:t>After TOC</w:t></w:r>"#));
    }

    #[test]
    fn clear_direct_formatting_for_indices_handles_empty_duplicates_unsorted_and_out_of_range() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>P0</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:i/></w:rPr><w:t>P1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:color w:val="123456"/></w:rPr><w:t>P2</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        // Empty indices returns input unchanged.
        let unchanged = clear_direct_formatting_for_indices(doc, &idx, &[]).unwrap();
        assert_eq!(unchanged, doc);

        // Unsorted + duplicate indices succeed without overlapping-span errors and match sorted unique.
        let deduped = clear_direct_formatting_for_indices(doc, &idx, &[2, 0, 2, 0]).unwrap();
        let canonical = clear_direct_formatting_for_indices(doc, &idx, &[0, 2]).unwrap();
        assert_eq!(deduped, canonical);
        assert!(!deduped.contains("<w:b/>"));
        assert!(deduped.contains("<w:i/>"));
        assert!(!deduped.contains("123456"));

        // Out-of-range index returns ReviewError::Edit.
        let err = clear_direct_formatting_for_indices(doc, &idx, &[0, 3]).unwrap_err();
        assert!(err.to_string().contains("out of range"));
    }

    #[test]
    fn imports_styles_with_transitive_dependencies_and_cycle_guard_in_ct_styles_order() {
        let target = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="24"/></w:rPr></w:rPrDefault></w:docDefaults>"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="NatureBody"><w:name w:val="NatureBody"/><w:rPr><w:sz w:val="20"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let reference = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
            r#"<w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>"#,
            r#"<w:latentStyles w:count="1"/>"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="character" w:styleId="Heading1Char"><w:name w:val="Heading 1 Char"/><w:link w:val="Heading1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="NatureBody"><w:name w:val="NatureBody"/><w:basedOn w:val="Normal"/><w:rPr><w:sz w:val="22"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="NatureBody"/><w:next w:val="NatureBody"/><w:link w:val="Heading1Char"/></w:style>"#,
            r#"</w:styles>"#,
        );

        let opts_no_overwrite = StyleImportOptions {
            style_ids: vec!["Heading1".to_string()],
            overwrite: false,
        };
        let (merged1, rep1) =
            import_styles_xml(Some(target), reference, &opts_no_overwrite).unwrap();
        assert_eq!(rep1.imported_styles, vec!["Heading1", "Heading1Char"]);
        assert_eq!(rep1.skipped_styles, vec!["NatureBody", "Normal"]);
        assert!(
            rep1.transitive_dependencies
                .contains(&"Heading1Char".to_string())
        );
        assert!(
            merged1.contains(r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml""#)
        );
        assert!(merged1.contains(r#"<w:sz w:val="20"/>"#));
        // Strict CT_Styles order: docDefaults precedes all <w:style> elements
        assert!(merged1.find("<w:docDefaults>").unwrap() < merged1.find("<w:style ").unwrap());

        let opts_overwrite = StyleImportOptions {
            style_ids: vec!["Heading1".to_string()],
            overwrite: true,
        };
        let (merged2, rep2) = import_styles_xml(Some(target), reference, &opts_overwrite).unwrap();
        assert_eq!(rep2.imported_styles, vec!["Heading1", "Heading1Char"]);
        assert_eq!(rep2.overwritten_styles, vec!["NatureBody", "Normal"]);
        assert!(merged2.contains(r#"<w:sz w:val="22"/>"#));
    }

    #[test]
    fn sync_line_number_character_style_creates_and_merges_in_strict_ct_style_and_rpr_order() {
        let base = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="character" w:default="1" w:styleId="DefaultParagraphFont"><w:name w:val="Default Paragraph Font"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let created = sync_line_number_character_style(
            base,
            &LineNumberStyleSpec {
                font: Some("Times New Roman".to_string()),
                east_asia: None,
                size_pt: Some(9.0),
                color: Some("666666".to_string()),
            },
        )
        .unwrap();

        assert!(created.contains(r#"<w:style w:type="character" w:styleId="LineNumber">"#));
        let st_slice = &created[created.find(r#"w:styleId="LineNumber""#).unwrap()..];
        let pos = |t: &str| st_slice.find(t).unwrap();
        assert!(pos("<w:name ") < pos("<w:basedOn "));
        assert!(pos("<w:basedOn ") < pos("<w:rPr>"));
        assert!(pos("<w:rFonts ") < pos("<w:color "));
        assert!(pos("<w:color ") < pos("<w:sz "));
        assert!(pos("<w:sz ") < pos("<w:szCs "));
        assert!(st_slice.contains(r#"<w:sz w:val="18"/>"#));
        assert!(st_slice.contains(r#"<w:color w:val="666666"/>"#));

        // Second sync updating ONLY color preserves existing rFonts and sz/szCs.
        let updated = sync_line_number_character_style(
            &created,
            &LineNumberStyleSpec {
                color: Some("#888888".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(updated.contains(r#"w:ascii="Times New Roman""#));
        assert!(updated.contains(r#"<w:sz w:val="18"/>"#));
        assert!(updated.contains(r#"<w:color w:val="888888"/>"#));
    }

    #[test]
    fn runtime_catalog_resolves_based_on_numbering_and_heading_flags() {
        let xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="宋体"/><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="7"/></w:numPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:rFonts w:ascii="Arial"/><w:b/><w:color w:val="1f4e79"/><w:sz w:val="28"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/><w:basedOn w:val="Normal"/><w:pPr><w:snapToGrid w:val="0"/></w:pPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let cat = parse_styles_runtime_catalog(xml).unwrap();
        assert_eq!(cat.default_paragraph_style_id.as_deref(), Some("Normal"));

        let h1 = cat.resolve("Heading1");
        assert_eq!(h1.font_ascii.as_deref(), Some("Arial"));
        assert_eq!(h1.font_east_asia.as_deref(), Some("宋体"));
        assert_eq!(h1.size_half_pt, Some(28));
        assert_eq!(h1.color.as_deref(), Some("1F4E79"));
        assert_eq!(h1.bold, Some(true));
        assert_eq!(h1.num_id, Some(7));
        assert_eq!(h1.ilvl, Some(0));
        assert_eq!(h1.outline_lvl, Some(0));
        assert!(cat.is_heading_style("Heading1"));
        assert!(!cat.is_heading_style("Normal"));

        let bib = cat.resolve("Bibliography");
        assert_eq!(bib.snap_to_grid, Some(false));
        assert_eq!(bib.font_ascii.as_deref(), Some("Calibri"));
    }

    #[test]
    fn insert_toc_field_with_opts_supports_custom_levels_localized_labels_and_populate() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Preamble</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>1.1 Context</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading3"/></w:pPr><w:r><w:t>1.1.1 Detail</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>附图 1 合成实验示意图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 1 | Synthetic sensitivity panel.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>附表 1 模型参数表</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        // Custom outline levels "1-2" with populate = true excludes Heading3
        let with_toc = insert_toc_field_with_opts(
            doc,
            &ParaSelector::Index(0),
            TocKind::Toc,
            Some("Contents"),
            &TocInsertOptions {
                levels: Some("1-2".to_string()),
                label: None,
                populate: true,
                wrap_sdt: false,
            },
            None,
        )
        .unwrap();
        verify_well_formed_xml(&with_toc).unwrap();
        assert!(!with_toc.contains("w:dirty"));
        assert!(with_toc.contains(r#"TOC \o "1-2" \h \z \u"#));
        assert!(with_toc.contains(r#"<w:pStyle w:val="TOC1"/>"#));
        assert!(with_toc.contains(r#"<w:pStyle w:val="TOC2"/>"#));
        assert!(!with_toc.contains(r#"<w:pStyle w:val="TOC3"/>"#));
        assert!(with_toc.contains("1. Introduction"));
        assert!(with_toc.contains("1.1 Context"));
        assert!(with_toc.contains(r#"<w:hyperlink w:anchor="_Toc"#));
        assert!(with_toc.contains("PAGEREF _Toc"));

        // Localized labels: 附图, Extended Data Fig., 附表
        let with_zh_tof = insert_toc_field_with_opts(
            doc,
            &ParaSelector::Index(0),
            TocKind::Tof,
            None,
            &TocInsertOptions {
                levels: None,
                label: Some("附图".to_string()),
                populate: true,
                wrap_sdt: false,
            },
            None,
        )
        .unwrap();
        assert!(with_zh_tof.contains(r#"TOC \h \z \c "附图""#));
        assert!(with_zh_tof.contains(r#"<w:pStyle w:val="TableofFigures"/>"#));
        assert!(with_zh_tof.contains("附图 1 合成实验示意图</w:t></w:r><w:r><w:tab/>"));
        assert!(!with_zh_tof.contains(
            "Extended Data Fig. 1 | Synthetic sensitivity panel.</w:t></w:r><w:r><w:tab/>"
        ));

        let with_ed_tof = insert_toc_field_with_opts(
            doc,
            &ParaSelector::Index(0),
            TocKind::Tof,
            None,
            &TocInsertOptions {
                levels: None,
                label: Some("Extended Data Fig.".to_string()),
                populate: true,
                wrap_sdt: true,
            },
            None,
        )
        .unwrap();
        assert!(with_ed_tof.contains(r#"<w:docPartGallery w:val="Table of Figures"/>"#));
        assert!(with_ed_tof.contains(
            "Extended Data Fig. 1 | Synthetic sensitivity panel.</w:t></w:r><w:r><w:tab/>"
        ));

        let with_zh_lot = insert_toc_field_with_opts(
            doc,
            &ParaSelector::Index(0),
            TocKind::Lot,
            None,
            &TocInsertOptions {
                levels: None,
                label: Some("附表".to_string()),
                populate: true,
                wrap_sdt: false,
            },
            None,
        )
        .unwrap();
        assert!(with_zh_lot.contains(r#"TOC \h \z \c "附表""#));
        assert!(with_zh_lot.contains("附表 1 模型参数表</w:t></w:r><w:r><w:tab/>"));

        // Rejects invalid level ranges and quoted labels
        assert!(
            insert_toc_field_with_opts(
                doc,
                &ParaSelector::Index(0),
                TocKind::Toc,
                None,
                &TocInsertOptions {
                    levels: Some("4-2".to_string()),
                    ..Default::default()
                },
                None,
            )
            .is_err()
        );
        assert!(
            insert_toc_field_with_opts(
                doc,
                &ParaSelector::Index(0),
                TocKind::Tof,
                None,
                &TocInsertOptions {
                    label: Some(r#"Bad"Label"#.to_string()),
                    ..Default::default()
                },
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn harden_toc_styles_computes_tab_pos_and_hardens_fonts_preserving_unrelated_styles() {
        // US Letter with 1.25in (1800 twips) margins -> 12240 - 3600 = 8640 twips
        let doc_letter = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Hello</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1800" w:bottom="1440" w:left="1800"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let styles_in = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:pPr><w:spacing w:after="100"/><w:tabs><w:tab w:val="right" w:pos="7000"/></w:tabs></w:pPr><w:rPr><w:rFonts w:asciiTheme="minorHAnsi" w:eastAsiaTheme="minorEastAsia"/><w:sz w:val="22"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );

        let (hardened, rep) =
            harden_toc_styles(doc_letter, styles_in, &HardenTocStylesOptions::default()).unwrap();
        verify_well_formed_xml(&hardened).unwrap();
        assert_eq!(rep.tab_pos_twips, 8640);
        assert_eq!(rep.page_width_twips, 12240);
        assert_eq!(rep.margin_left_twips, 1800);
        assert_eq!(rep.margin_right_twips, 1800);
        assert_eq!(rep.latin_font, "Times New Roman");
        assert_eq!(rep.east_asia_font, "SimSun");
        assert_eq!(rep.updated_styles, vec!["TOC1"]);
        assert_eq!(rep.created_styles, vec!["TOC2", "TOC3", "TableofFigures"]);

        // Normal style untouched
        assert!(hardened.contains(
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:style>"#
        ));
        // TOC1 retains w:spacing and w:sz, strips theme attrs, adds explicit fonts + right dot-leader tab at 8640
        assert!(hardened.contains(r#"<w:spacing w:after="100"/>"#));
        assert!(hardened.contains(r#"<w:sz w:val="22"/>"#));
        assert!(!hardened.contains("asciiTheme"));
        assert!(!hardened.contains("eastAsiaTheme"));
        assert!(hardened.contains(r#"<w:tab w:val="right" w:leader="dot" w:pos="8640"/>"#));
        assert!(hardened.contains(r#"w:ascii="Times New Roman""#));
        assert!(hardened.contains(r#"w:eastAsia="SimSun""#));
        assert!(hardened.contains(r#"w:styleId="TOC2""#));
        assert!(hardened.contains(r#"w:styleId="TOC3""#));
        assert!(hardened.contains(r#"w:styleId="TableofFigures""#));

        // Idempotent second pass makes zero updates
        let (again, rep2) =
            harden_toc_styles(doc_letter, &hardened, &HardenTocStylesOptions::default()).unwrap();
        assert_eq!(again, hardened);
        assert!(rep2.updated_styles.is_empty());
        assert!(rep2.created_styles.is_empty());

        // Missing <w:sectPr> falls back to A4 portrait (11906 - 2880 = 9026) and supports custom fonts + dry_run
        let doc_no_sect = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Test</w:t></w:r></w:p></w:body></w:document>"#;
        let (dry_out, dry_rep) = harden_toc_styles(
            doc_no_sect,
            styles_in,
            &HardenTocStylesOptions {
                font: Some("Georgia".to_string()),
                east_asia_font: Some("宋体".to_string()),
                include_table_of_figures: false,
                levels: None,
                dry_run: true,
            },
        )
        .unwrap();
        assert_ne!(dry_out, styles_in);
        verify_well_formed_xml(&dry_out).unwrap();
        assert!(dry_out.contains(r#"w:styleId="TOC2""#));
        assert!(dry_rep.dry_run);
        assert_eq!(dry_rep.tab_pos_twips, 9026);
        assert_eq!(dry_rep.latin_font, "Georgia");
        assert_eq!(dry_rep.east_asia_font, "宋体");
        assert_eq!(dry_rep.created_styles, vec!["TOC2", "TOC3"]);

        // Localized template where TOC1 has styleId="a3" and name="toc 1"
        let localized_styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="a"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="a3"><w:name w:val="toc 1"/><w:basedOn w:val="a"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let (loc_out, loc_rep) = harden_toc_styles(
            doc_no_sect,
            localized_styles,
            &HardenTocStylesOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&loc_out).unwrap();
        assert_eq!(loc_rep.updated_styles, vec!["a3"]);
        assert_eq!(
            loc_rep.created_styles,
            vec!["TOC2", "TOC3", "TableofFigures"]
        );
        assert!(loc_out.contains(r#"<w:basedOn w:val="a"/>"#));
        assert!(loc_out.contains(r#"<w:tab w:val="right" w:leader="dot" w:pos="9026"/>"#));

        // Non-zero w:gutter (11906 - 1304 - 1304 - 284 = 9014) is subtracted from TOC tab stop.
        let doc_gutter = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Hello</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let (gutter_out, gutter_rep) =
            harden_toc_styles(doc_gutter, styles_in, &HardenTocStylesOptions::default()).unwrap();
        verify_well_formed_xml(&gutter_out).unwrap();
        assert_eq!(gutter_rep.tab_pos_twips, 9014);
        assert!(gutter_out.contains(r#"<w:tab w:val="right" w:leader="dot" w:pos="9014"/>"#));
    }

    #[test]
    fn harden_bibliography_styles_enforces_snap_fonts_hanging_indent_strict_order_and_idempotency()
    {
        // Out-of-order existing ZoteroBibliography + theme fonts + missing snapToGrid + missing Bibliography
        let styles_in = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="ZoteroBibliography"><w:rPr><w:sz w:val="20"/><w:rFonts w:asciiTheme="minorHAnsi" w:eastAsiaTheme="minorEastAsia"/></w:rPr><w:name w:val="Zotero Bibliography"/><w:basedOn w:val="Normal"/><w:pPr><w:ind w:firstLine="240"/><w:spacing w:after="80"/></w:pPr></w:style>"#,
            r#"</w:styles>"#,
        );

        let opts = HardenBibliographyStyleOptions::default();
        let (hardened, rep) = harden_bibliography_styles(styles_in, &opts).unwrap();
        verify_well_formed_xml(&hardened).unwrap();
        assert_eq!(rep.styles_updated, 1);
        assert_eq!(rep.styles_created, 0);
        assert_eq!(rep.updated_styles, vec!["ZoteroBibliography"]);
        assert_eq!(rep.latin_font, "Times New Roman");
        assert_eq!(rep.east_asia_font, "SimSun");
        assert_eq!(rep.hanging_twips, 420);

        assert!(hardened.contains(r#"<w:snapToGrid w:val="0"/>"#));
        assert!(hardened.contains(r#"w:ascii="Times New Roman""#));
        assert!(hardened.contains(r#"w:eastAsia="SimSun""#));
        assert!(!hardened.contains("asciiTheme"));
        assert!(!hardened.contains("eastAsiaTheme"));
        assert!(!hardened.contains("w:firstLine"));
        assert!(hardened.contains(r#"<w:ind w:hanging="420" w:left="420"/>"#));
        assert!(hardened.contains(r#"<w:spacing w:after="80"/>"#));

        // Strict CT_Style, CT_PPr, CT_RPr child order
        let zb = &hardened[hardened.find(r#"w:styleId="ZoteroBibliography""#).unwrap()..];
        let pos = |t: &str| zb.find(t).unwrap();
        assert!(pos("<w:name ") < pos("<w:basedOn "));
        assert!(pos("<w:basedOn ") < pos("<w:pPr>"));
        assert!(pos("<w:pPr>") < pos("<w:rPr>"));
        assert!(pos("<w:snapToGrid ") < pos("<w:spacing "));
        assert!(pos("<w:spacing ") < pos("<w:ind "));
        assert!(pos("<w:rFonts ") < pos("<w:sz "));

        // Zero-touch idempotency on second pass
        let (again, rep2) = harden_bibliography_styles(&hardened, &opts).unwrap();
        assert_eq!(rep2.styles_updated, 0);
        assert_eq!(rep2.styles_created, 0);
        assert_eq!(rep2.unchanged_styles, vec!["ZoteroBibliography"]);
        assert_eq!(again, hardened);

        // Creating Bibliography when missing with custom hanging twips and spacing
        let minimal = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let custom_opts = HardenBibliographyStyleOptions {
            font: Some("Georgia".to_string()),
            east_asia_font: Some("宋体".to_string()),
            hanging_twips: 480,
            space_before_twips: Some(0),
            space_after_twips: Some(160),
            line_spacing: Some(LineSpacingSpec::Multiple(1.15)),
            font_size_half_pt: None,
            create_if_missing: true,
            create_zotero_bibliography: false,
            dry_run: false,
        };
        let (created, crep) = harden_bibliography_styles(minimal, &custom_opts).unwrap();
        verify_well_formed_xml(&created).unwrap();
        assert_eq!(crep.styles_created, 1);
        assert_eq!(crep.created_styles, vec!["Bibliography"]);
        assert!(created.contains(r#"w:styleId="Bibliography""#));
        assert!(created.contains(r#"<w:snapToGrid w:val="0"/>"#));
        assert!(created.contains(r#"<w:ind w:left="480" w:hanging="480"/>"#));
        assert!(created.contains(r#"w:before="0""#));
        assert!(created.contains(r#"w:after="160""#));
        assert!(created.contains(r#"w:line="276" w:lineRule="auto""#));
        assert!(created.contains(r#"w:ascii="Georgia""#));
        assert!(created.contains(r#"w:eastAsia="宋体""#));

        // Second pass on created style is zero-touch idempotent
        let (created_again, crep2) = harden_bibliography_styles(&created, &custom_opts).unwrap();
        assert_eq!(crep2.styles_updated, 0);
        assert_eq!(crep2.styles_created, 0);
        assert_eq!(created_again, created);
    }

    #[test]
    fn harden_bibliography_styles_font_size_strict_ct_rpr_order_and_idempotency() {
        let styles_in = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/><w:rPr><w:color w:val="000000"/><w:sz w:val="21"/><w:lang w:val="en-US" w:eastAsia="zh-CN"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="ZoteroBibliography"><w:name w:val="Zotero Bibliography"/><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );

        let opts = HardenBibliographyStyleOptions {
            font_size_half_pt: Some(15), // 7.5pt (六号)
            ..Default::default()
        };
        let (hardened, rep) = harden_bibliography_styles(styles_in, &opts).unwrap();
        verify_well_formed_xml(&hardened).unwrap();
        assert_eq!(rep.font_size_half_pt, Some(15));
        assert_eq!(rep.styles_updated, 2);
        assert_eq!(rep.styles_created, 0);

        // Verify strict CT_RPr order on Bibliography: rFonts < color < sz < szCs < lang
        let bib_start = hardened.find(r#"w:styleId="Bibliography""#).unwrap();
        let bib_end = hardened[bib_start..].find("</w:style>").unwrap() + bib_start;
        let bib = &hardened[bib_start..bib_end];
        let pos = |t: &str| bib.find(t).unwrap();
        assert!(pos("<w:rFonts ") < pos("<w:color "));
        assert!(pos("<w:color ") < pos(r#"<w:sz w:val="15"/>"#));
        assert!(pos(r#"<w:sz w:val="15"/>"#) < pos(r#"<w:szCs w:val="15"/>"#));
        assert!(pos(r#"<w:szCs w:val="15"/>"#) < pos("<w:lang "));

        // Verify ZoteroBibliography also received sz/szCs = 15
        let zb_start = hardened.find(r#"w:styleId="ZoteroBibliography""#).unwrap();
        let zb = &hardened[zb_start..];
        assert!(zb.contains(r#"<w:sz w:val="15"/><w:szCs w:val="15"/>"#));

        // Zero-touch idempotent second pass
        let (again, rep2) = harden_bibliography_styles(&hardened, &opts).unwrap();
        assert_eq!(again, hardened);
        assert_eq!(rep2.styles_updated, 0);
        assert_eq!(rep2.font_size_half_pt, Some(15));

        // Creating a fresh Bibliography style includes sz/szCs
        let minimal = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#;
        let (created, crep) = harden_bibliography_styles(minimal, &opts).unwrap();
        assert_eq!(crep.styles_created, 1);
        assert!(created.contains(r#"<w:sz w:val="15"/><w:szCs w:val="15"/>"#));

        // Invalid half-point size 0 rejected
        let bad_opts = HardenBibliographyStyleOptions {
            font_size_half_pt: Some(0),
            ..Default::default()
        };
        assert!(harden_bibliography_styles(styles_in, &bad_opts).is_err());
    }

    #[test]
    fn harden_bibliography_paragraphs_size_and_keep_next_bilingual_zotero_and_plain() {
        // 1. Multi-paragraph ADDIN ZOTERO_BIBL with bilingual pairs, monolingual entry, hyperlink, and back matter
        let zotero_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body>"#,
            // p0: Body prose (must remain untouched)
            r#"<w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Body text before references.</w:t></w:r></w:p>"#,
            // p1: References heading (must remain untouched)
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>参考文献：</w:t></w:r></w:p>"#,
            // p2: ZOTERO_BIBL start + [1] Chinese entry (needs keepNext + size 15)
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:spacing w:line="240"/></w:pPr>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:sz w:val="21"/><w:vertAlign w:val="baseline"/></w:rPr><w:t>[1] 张三, 李四. 气候变化研究[J]. 示例学报, 2024, 10(1): 1-8.</w:t></w:r>"#,
            r#"</w:p>"#,
            // p3: Unnumbered parallel English entry for [1] (needs size 15, must NOT get keepNext)
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
            r#"<w:r><w:t>Zhang S, Li S. Climate change study[J]. Journal of Examples, 2024, 10(1): 1-8. </w:t></w:r>"#,
            r#"<w:hyperlink r:id="rId1"><w:r><w:rPr><w:i/><w:sz w:val="20"/></w:rPr><w:t>https://doi.org/10.1000/test</w:t></w:r></w:hyperlink>"#,
            r#"</w:p>"#,
            // p4: Monolingual English [2] (needs size 15, must NOT get keepNext)
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:rPr><w:sz w:val="21"/></w:rPr><w:t>[2] Smith A, Jones B. Global diagnostics. Nature, 2023, 600: 10-15.</w:t></w:r></w:p>"#,
            // p5: Numbered Chinese [3] with explicitly disabled keepNext="0" (needs keepNext enabled + size 15)
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:keepNext w:val="0"/><w:ind w:hanging="420"/></w:pPr><w:r><w:t>[3] 王五. 大气环流诊断[J]. 气象示例, 2022, 8(2): 20-30.</w:t></w:r></w:p>"#,
            // p6: Parallel English for [3] + ZOTERO_BIBL end (needs size 15, must NOT get keepNext)
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>Wang W. Atmospheric circulation diagnostics[J]. Meteo Example, 2022, 8(2): 20-30.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // p7..p10: Post-bibliography English back matter (must remain 100% untouched!)
            r#"<w:p><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>Synthetic Regional Climate Analysis</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:sz w:val="21"/></w:rPr><w:t>ZHANG San1, LI Si2*</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:sz w:val="18"/></w:rPr><w:t>(1. School of Sciences, Example University, City 100000, China)</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:sz w:val="21"/></w:rPr><w:t>Abstract: This study evaluates synthetic patterns.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let (updated, rep) = harden_bibliography_paragraphs(zotero_doc, Some(15), true).unwrap();
        verify_well_formed_xml(&updated).unwrap();
        let idx = DocumentIndex::parse(&updated).unwrap();
        assert!(validate_citations(&updated, &idx).is_ok());

        assert_eq!(rep.bib_paragraphs_scanned, 5);
        assert_eq!(rep.keep_next_added, 2);
        assert_eq!(rep.keep_next_para_indices, vec![2, 5]);
        assert_eq!(rep.paras_resized, 5);
        assert_eq!(rep.runs_resized, 6); // p2(1) + p3(2 incl hyperlink) + p4(1) + p5(1) + p6(1)
        assert_eq!(rep.font_size_half_pt, Some(15));
        assert!(rep.keep_next_bilingual);

        // Verify strict CT_PPr order on p2: pStyle < keepNext < spacing
        let p2_xml = idx.paragraphs[2].span.slice(&updated);
        assert!(p2_xml.contains("<w:keepNext/>"));
        assert!(p2_xml.find("<w:pStyle").unwrap() < p2_xml.find("<w:keepNext/>").unwrap());
        assert!(p2_xml.find("<w:keepNext/>").unwrap() < p2_xml.find("<w:spacing").unwrap());
        // Verify strict CT_RPr order on p2 text run: rFonts < sz < szCs < vertAlign
        assert!(p2_xml.find("<w:rFonts").unwrap() < p2_xml.find(r#"<w:sz w:val="15"/>"#).unwrap());
        assert!(
            p2_xml.find(r#"<w:sz w:val="15"/>"#).unwrap()
                < p2_xml.find(r#"<w:szCs w:val="15"/>"#).unwrap()
        );
        assert!(
            p2_xml.find(r#"<w:szCs w:val="15"/>"#).unwrap() < p2_xml.find("<w:vertAlign").unwrap()
        );
        // Field code runs must NOT gain <w:rPr>
        assert!(p2_xml.contains(r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#));
        assert!(p2_xml.contains(r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL"#));

        // p3, p4, p6 must NOT have keepNext; p5 must have enabled <w:keepNext/>
        assert!(!idx.paragraphs[3].span.slice(&updated).contains("keepNext"));
        assert!(!idx.paragraphs[4].span.slice(&updated).contains("keepNext"));
        assert!(
            idx.paragraphs[5]
                .span
                .slice(&updated)
                .contains("<w:keepNext/>")
        );
        assert!(
            !idx.paragraphs[5]
                .span
                .slice(&updated)
                .contains(r#"w:val="0""#)
        );
        assert!(!idx.paragraphs[6].span.slice(&updated).contains("keepNext"));

        // Hyperlink run inside p3 resized while preserving italic <w:i/>
        let p3_xml = idx.paragraphs[3].span.slice(&updated);
        assert!(p3_xml.contains(r#"<w:rPr><w:i/><w:sz w:val="15"/><w:szCs w:val="15"/></w:rPr>"#));

        // Body prose and post-ref back matter remain untouched
        assert!(
            idx.paragraphs[0]
                .span
                .slice(&updated)
                .contains(r#"<w:sz w:val="24"/>"#)
        );
        assert!(
            idx.paragraphs[1]
                .span
                .slice(&updated)
                .contains(r#"<w:sz w:val="28"/>"#)
        );
        assert!(
            idx.paragraphs[7]
                .span
                .slice(&updated)
                .contains(r#"<w:sz w:val="28"/>"#)
        );
        assert!(
            idx.paragraphs[8]
                .span
                .slice(&updated)
                .contains(r#"<w:sz w:val="21"/>"#)
        );
        assert!(
            idx.paragraphs[9]
                .span
                .slice(&updated)
                .contains(r#"<w:sz w:val="18"/>"#)
        );
        assert!(
            idx.paragraphs[10]
                .span
                .slice(&updated)
                .contains(r#"<w:sz w:val="21"/>"#)
        );
        assert!(!idx.paragraphs[10].span.slice(&updated).contains("keepNext"));

        // Zero-touch idempotency on second pass
        let (again, rep2) = harden_bibliography_paragraphs(&updated, Some(15), true).unwrap();
        assert_eq!(again, updated);
        assert_eq!(rep2.keep_next_added, 0);
        assert_eq!(rep2.runs_resized, 0);
        assert_eq!(rep2.paras_resized, 0);

        // 2. Plain-text References section (no ZOTERO_BIBL, no Bibliography style) stops before back matter
        let plain_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>参考文献</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>1. 陈甲, 周乙. 区域降水模拟[J]. 气象科学, 2024, 44(1): 1-9.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Chen J, Zhou Y. Regional precipitation simulation[J]. Journal of Meteorological Sciences, 2024, 44(1): 1-9.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>2. 赵丙. 另一篇中文文献[J]. 示例刊, 2023, 9(2): 5-12.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Regional Precipitation Modeling Study</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>CHEN Jia1, ZHOU Yi2*</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>(1. School of Sciences, Example University, City 100000)</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Abstract: We simulate precipitation events.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let (plain_out, plain_rep) =
            harden_bibliography_paragraphs(plain_doc, Some(15), true).unwrap();
        verify_well_formed_xml(&plain_out).unwrap();
        let pidx = DocumentIndex::parse(&plain_out).unwrap();
        assert_eq!(plain_rep.bib_paragraphs_scanned, 3);
        assert_eq!(plain_rep.keep_next_para_indices, vec![1]);
        assert_eq!(plain_rep.paras_resized, 3);
        // p1 gets <w:pPr><w:keepNext/></w:pPr>; p3 (last CJK entry before English title) does NOT!
        assert!(
            pidx.paragraphs[1]
                .span
                .slice(&plain_out)
                .contains("<w:pPr><w:keepNext/></w:pPr>")
        );
        assert!(
            !pidx.paragraphs[3]
                .span
                .slice(&plain_out)
                .contains("keepNext")
        );
        // Post-ref English Title / Authors / Affiliation / Abstract remain untouched
        for back_i in 4..=7 {
            assert!(
                !pidx.paragraphs[back_i]
                    .span
                    .slice(&plain_out)
                    .contains(r#"w:val="15""#),
                "back-matter p{back_i} should not be resized"
            );
        }

        // Dry run returns transformed preview XML while populating counts
        let (dry_xml, dry_rep) = harden_bibliography_paragraphs_with_opts(
            plain_doc,
            &BibParaHardeningOptions {
                font_size_half_pt: Some(15),
                keep_next_bilingual: true,
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_ne!(dry_xml, plain_doc);
        verify_well_formed_xml(&dry_xml).unwrap();
        assert!(dry_xml.contains("<w:keepNext/>"));
        assert!(dry_rep.dry_run);
        assert_eq!(dry_rep.keep_next_added, 1);
        assert_eq!(dry_rep.paras_resized, 3);
    }

    #[test]
    fn insert_or_refresh_toc_field_with_opts_refreshes_sdt_toc_with_cover_table_at_p0() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0 inside cover table (would fail default Index(0) insertion!)
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cover Title</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // Existing SDT TOC later in document
            r#"<w:sdt><w:sdtPr><w:id w:val="12345"/><w:docPartObj><w:docPartGallery w:val="Table of Contents"/><w:docPartUnique/></w:docPartObj></w:sdtPr><w:sdtContent>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="TOCHeading"/></w:pPr><w:r><w:t>Table of Contents</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="TOC1"/></w:pPr><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Stale Entry ... 9</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"</w:sdtContent></w:sdt>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Overview</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>1.1 Methods</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Body intro.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let (refreshed, rep) = insert_or_refresh_toc_field_with_opts(
            doc,
            None,
            TocKind::Toc,
            None,
            &TocInsertOptions {
                populate: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        verify_well_formed_xml(&refreshed).unwrap();
        assert!(rep.refreshed_existing);
        assert!(rep.populated);
        assert_eq!(rep.toc_fields_updated, 1);
        assert_eq!(rep.sdt_toc_fields_updated, 1);
        assert_eq!(rep.entries_populated, 2);
        assert!(rep.warnings.is_empty());
        assert!(!refreshed.contains("Stale Entry ... 9"));
        assert!(refreshed.contains("1. Overview"));
        assert!(refreshed.contains("1.1 Methods"));

        let idx = DocumentIndex::parse(&refreshed).unwrap();
        let toc_count = idx
            .fields
            .iter()
            .filter(|f| {
                f.balanced
                    && f.instr_text
                        .trim_start()
                        .to_ascii_uppercase()
                        .starts_with("TOC")
            })
            .count();
        assert_eq!(toc_count, 1);

        // Passing explicit after_para on a doc that already has a TOC inserts at target + emits warning.
        let (dup_xml, dup_rep) = insert_or_refresh_toc_field_with_opts(
            &refreshed,
            Some(&ParaSelector::Anchor("Body intro.".to_string())),
            TocKind::Toc,
            None,
            &TocInsertOptions {
                populate: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        verify_well_formed_xml(&dup_xml).unwrap();
        assert!(!dup_rep.refreshed_existing);
        assert!(!dup_rep.warnings.is_empty());
        let dup_idx = DocumentIndex::parse(&dup_xml).unwrap();
        let dup_toc_count = dup_idx
            .fields
            .iter()
            .filter(|f| {
                f.balanced
                    && f.instr_text
                        .trim_start()
                        .to_ascii_uppercase()
                        .starts_with("TOC")
            })
            .count();
        assert_eq!(dup_toc_count, 2);
    }

    #[test]
    fn build_bib_ind_xml_strips_char_indents() {
        let existing = r#"<w:ind w:left="420" w:hanging="420" w:firstLine="240" w:firstLineChars="200" w:leftChars="100" w:hangingChars="100"/>"#;
        let (rebuilt, changed) = build_bib_ind_xml(Some(existing), 420);
        assert!(changed);
        assert!(!rebuilt.contains("w:firstLine"));
        assert!(!rebuilt.contains("w:firstLineChars"));
        assert!(!rebuilt.contains("w:leftChars"));
        assert!(!rebuilt.contains("w:hangingChars"));
        assert!(rebuilt.contains(r#"w:left="420""#));
        assert!(rebuilt.contains(r#"w:hanging="420""#));

        let (again, changed_again) = build_bib_ind_xml(Some(&rebuilt), 420);
        assert!(!changed_again);
        assert_eq!(again, rebuilt);
    }

    #[test]
    fn harden_bib_paragraphs_clears_first_line_normalizes_ppr_rpr_and_is_idempotent() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            // p0: Body prose with firstLine/firstLineChars (must remain untouched)
            r#"<w:p><w:pPr><w:ind w:firstLine="420" w:firstLineChars="200"/></w:pPr><w:r><w:t>Body text.</w:t></w:r></w:p>"#,
            // p1: Bilingual CJK bib entry needing keepNext + clearing firstLine/firstLineChars + normalizing <w:pPr><w:rPr> before pPrChange
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:firstLine="420" w:firstLineChars="200"/><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="等线"/><w:sz w:val="24"/></w:rPr><w:pPrChange w:id="1" w:author="Tester" w:date="2025-01-01T00:00:00Z"><w:pPr><w:ind w:firstLine="420"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>[1] 张三. 气候研究[J]. 示例学报, 2024, 1(1): 1-5.</w:t></w:r></w:p>"#,
            // p2: Parallel English entry with leftChars/hangingChars/hanging="0" and no <w:rPr>
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:leftChars="100" w:hangingChars="200" w:hanging="0"/></w:pPr><w:r><w:t>Zhang S. Climate study[J]. Journal of Examples, 2024, 1(1): 1-5.</w:t></w:r></w:p>"#,
            // p3: Clean bib entry with proper hanging indent and no <w:rPr>
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:left="420" w:hanging="420"/></w:pPr><w:r><w:t>[2] Smith A. Clean entry. Nature, 2023, 600: 1-2.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let opts = BibParaHardeningOptions {
            font_size_half_pt: Some(15),
            keep_next_bilingual: true,
            clear_first_line_indent: true,
            hanging_twips: Some(420),
            latin_font: Some("Times New Roman".to_string()),
            east_asia_font: Some("SimSun".to_string()),
            normalize_ppr_rpr: true,
            dry_run: false,
        };

        // Dry run returns transformed preview XML and exact counts
        let dry_opts = BibParaHardeningOptions {
            dry_run: true,
            ..opts.clone()
        };
        let (dry_xml, dry_rep) = harden_bibliography_paragraphs_with_opts(doc, &dry_opts).unwrap();
        assert_ne!(dry_xml, doc);
        verify_well_formed_xml(&dry_xml).unwrap();
        assert!(dry_xml.contains("<w:keepNext/>"));
        assert!(dry_rep.dry_run);
        assert_eq!(dry_rep.bib_paragraphs_scanned, 3);
        assert_eq!(dry_rep.keep_next_added, 1);
        assert_eq!(dry_rep.first_line_cleared, 2);
        assert_eq!(dry_rep.ppr_rpr_normalized, 3);

        // Apply mutations
        let (updated, rep) = harden_bibliography_paragraphs_with_opts(doc, &opts).unwrap();
        verify_well_formed_xml(&updated).unwrap();
        assert_eq!(rep.bib_paragraphs_scanned, 3);
        assert_eq!(rep.keep_next_added, 1);
        assert_eq!(rep.keep_next_para_indices, vec![1]);
        assert_eq!(rep.first_line_cleared, 2);
        assert_eq!(rep.ppr_rpr_normalized, 3);
        assert_eq!(rep.paras_resized, 3);

        let idx = DocumentIndex::parse(&updated).unwrap();
        // p0 body remains untouched
        let p0_xml = idx.paragraphs[0].span.slice(&updated);
        assert!(p0_xml.contains(r#"w:firstLine="420""#));
        assert!(p0_xml.contains(r#"w:firstLineChars="200""#));

        // p1 has keepNext, hanging ind, normalized <w:pPr><w:rPr> in strict CT_PPr order before pPrChange
        let p1_xml = idx.paragraphs[1].span.slice(&updated);
        assert!(p1_xml.contains("<w:keepNext/>"));
        assert!(p1_xml.contains(r#"<w:ind w:hanging="420" w:left="420"/>"#));
        assert!(!p1_xml.contains("w:firstLineChars"));
        assert!(p1_xml.contains(r#"w:ascii="Times New Roman""#));
        assert!(p1_xml.contains(r#"w:eastAsia="SimSun""#));
        assert!(p1_xml.contains(r#"<w:sz w:val="15"/><w:szCs w:val="15"/>"#));
        assert!(p1_xml.find("<w:pStyle").unwrap() < p1_xml.find("<w:keepNext/>").unwrap());
        assert!(p1_xml.find("<w:keepNext/>").unwrap() < p1_xml.find("<w:ind").unwrap());
        assert!(p1_xml.find("<w:ind").unwrap() < p1_xml.find("<w:rPr>").unwrap());
        assert!(p1_xml.find("</w:rPr>").unwrap() < p1_xml.find("<w:pPrChange").unwrap());
        // Tracked pPrChange inner <w:ind w:firstLine="420"/> preserved untouched
        assert!(p1_xml.contains(r#"<w:pPrChange w:id="1""#));

        // p2 cleared leftChars/hangingChars/hanging="0" -> 420tw hanging indent and inserted <w:rPr>
        let p2_xml = idx.paragraphs[2].span.slice(&updated);
        assert!(p2_xml.contains(r#"<w:ind w:hanging="420" w:left="420"/>"#));
        assert!(!p2_xml.contains("w:leftChars"));
        assert!(!p2_xml.contains("w:hangingChars"));

        // Second pass must be 100% zero-touch
        let (again, rep2) = harden_bibliography_paragraphs_with_opts(&updated, &opts).unwrap();
        assert_eq!(again, updated);
        assert_eq!(rep2.keep_next_added, 0);
        assert_eq!(rep2.first_line_cleared, 0);
        assert_eq!(rep2.ppr_rpr_normalized, 0);
        assert_eq!(rep2.runs_resized, 0);
        assert_eq!(rep2.paras_resized, 0);

        // Clean bib paragraph with hanging_twips: None and font_size_half_pt: None strips <w:ind> completely when empty
        let stale_no_hanging = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:firstLine="420" w:firstLineChars="200"/></w:pPr><w:r><w:t>[1] Author. Title. 2024.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:left="420" w:hanging="420"/></w:pPr><w:r><w:t>[2] Clean. Title. 2024.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let no_size_opts = BibParaHardeningOptions {
            clear_first_line_indent: true,
            hanging_twips: None,
            latin_font: Some("Times New Roman".to_string()),
            east_asia_font: Some("SimSun".to_string()),
            normalize_ppr_rpr: true,
            ..Default::default()
        };
        let (stripped, strip_rep) =
            harden_bibliography_paragraphs_with_opts(stale_no_hanging, &no_size_opts).unwrap();
        verify_well_formed_xml(&stripped).unwrap();
        assert_eq!(strip_rep.first_line_cleared, 1);
        assert_eq!(strip_rep.ppr_rpr_normalized, 0);
        let sidx = DocumentIndex::parse(&stripped).unwrap();
        assert!(!sidx.paragraphs[0].span.slice(&stripped).contains("<w:ind"));
        assert!(
            sidx.paragraphs[1]
                .span
                .slice(&stripped)
                .contains(r#"<w:ind w:left="420" w:hanging="420"/>"#)
        );
        let (stripped2, strip_rep2) =
            harden_bibliography_paragraphs_with_opts(&stripped, &no_size_opts).unwrap();
        assert_eq!(stripped2, stripped);
        assert_eq!(strip_rep2.first_line_cleared, 0);
    }

    #[test]
    fn merge_existing_style_preserves_untouched_ppr_rpr_revisions_and_ct_style_order() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1">"#,
            r#"<w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:qFormat/>"#,
            r#"<w:locked/><w:personal/><w:personalCompose/><w:personalReply/>"#,
            r#"<w:pPr>"#,
            r#"<w:keepNext/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="5"/></w:numPr>"#,
            r#"<w:pBdr><w:bottom w:val="single" w:sz="4"/></w:pBdr>"#,
            r#"<w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs>"#,
            r#"<w:spacing w:before="240" w:after="120"/><w:ind w:left="480" w:hanging="240"/>"#,
            r#"<w:outlineLvl w:val="0"/>"#,
            r#"<w:pPrChange w:id="1" w:author="A"><w:pPr><w:spacing w:before="100"/><w:jc w:val="right"/></w:pPr></w:pPrChange>"#,
            r#"</w:pPr>"#,
            r#"<w:rPr>"#,
            r#"<w:rFonts w:ascii="Calibri" w:eastAsia="宋体"/>"#,
            r#"<w:b/><w:color w:val="1F4E79"/><w:u w:val="single"/>"#,
            r#"<w:rPrChange w:id="2" w:author="A"><w:rPr><w:b w:val="0"/><w:color w:val="FF0000"/></w:rPr></w:rPrChange>"#,
            r#"</w:rPr>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:rsid w:val="00AA"/></mc:Choice><mc:Fallback><w:pPr><w:jc w:val="right"/></w:pPr></mc:Fallback></mc:AlternateContent>"#,
            r#"</w:style>"#,
            r#"<w:style w:type="table" w:styleId="TableGrid">"#,
            r#"<w:name w:val="Table Grid"/><w:locked/><w:personal/><w:rsid w:val="00123456"/><w:customMeta/>"#,
            r#"<w:tblPr><w:tblBorders/></w:tblPr><w:trPr><w:cantSplit/></w:trPr><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:tblStylePr w:type="firstRow"><w:rPr><w:b/></w:rPr></w:tblStylePr>"#,
            r#"</w:style>"#,
            r#"</w:styles>"#,
        );

        let updated = create_or_update_style(
            styles,
            &StyleSpec {
                style_id: "Heading1".to_string(),
                style_type: "paragraph".to_string(),
                font: Some("Times New Roman".to_string()),
                italic: Some(true),
                line_spacing: Some(LineSpacingSpec::Multiple(1.5)),
                first_line_twips: Some(420),
                align: Some(AlignKind::Center),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&updated).unwrap();

        let h1_span = find_style_span(&updated, "Heading1").unwrap().unwrap();
        let h1 = h1_span.slice(&updated);
        // Untouched pPr children and spacing attributes preserved
        assert!(h1.contains("<w:keepNext/>"));
        assert!(h1.contains(r#"<w:numPr><w:ilvl w:val="0"/><w:numId w:val="5"/></w:numPr>"#));
        assert!(h1.contains(r#"<w:pBdr><w:bottom w:val="single" w:sz="4"/></w:pBdr>"#));
        assert!(h1.contains(r#"<w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs>"#));
        assert!(h1.contains(r#"<w:outlineLvl w:val="0"/>"#));
        assert!(h1.contains(r#"w:before="240""#));
        assert!(h1.contains(r#"w:after="120""#));
        assert!(h1.contains(r#"w:line="360""#));
        assert!(h1.contains(r#"w:lineRule="auto""#));
        assert!(h1.contains(r#"w:left="480""#));
        assert!(h1.contains(r#"w:firstLine="420""#));
        assert!(!h1.contains(r#"w:hanging="240""#));
        assert!(h1.contains(r#"<w:jc w:val="center"/>"#));
        // Untouched rPr children and eastAsia font preserved
        assert!(h1.contains(r#"w:ascii="Times New Roman""#));
        assert!(h1.contains(r#"w:eastAsia="宋体""#));
        assert!(h1.contains("<w:b/>"));
        assert!(h1.contains("<w:i/><w:iCs/>"));
        assert!(h1.contains(r#"<w:color w:val="1F4E79"/>"#));
        assert!(h1.contains(r#"<w:u w:val="single"/>"#));
        // *PrChange and mc:Fallback snapshots untouched
        assert!(h1.contains(
            r#"<w:pPrChange w:id="1" w:author="A"><w:pPr><w:spacing w:before="100"/><w:jc w:val="right"/></w:pPr></w:pPrChange>"#
        ));
        assert!(h1.contains(
            r#"<w:rPrChange w:id="2" w:author="A"><w:rPr><w:b w:val="0"/><w:color w:val="FF0000"/></w:rPr></w:rPrChange>"#
        ));
        assert!(h1.contains(r#"<mc:Fallback><w:pPr><w:jc w:val="right"/></w:pPr></mc:Fallback>"#));

        // Strict CT_PPr and CT_RPr ordering
        let p = |tag: &str| h1.find(tag).unwrap();
        assert!(p("<w:keepNext/>") < p("<w:numPr>"));
        assert!(p("<w:tabs>") < p("<w:spacing "));
        assert!(p("<w:spacing ") < p("<w:ind "));
        assert!(p("<w:ind ") < p(r#"<w:jc w:val="center"/>"#));
        assert!(p(r#"<w:jc w:val="center"/>"#) < p("<w:outlineLvl "));
        assert!(p("<w:outlineLvl ") < p("<w:pPrChange "));
        assert!(p("</w:rPr>") < p("<mc:AlternateContent>"));
        assert!(p("<w:rFonts ") < p("<w:b/>"));
        assert!(p("<w:b/>") < p("<w:i/>"));
        assert!(p("<w:iCs/>") < p("<w:color "));
        assert!(p("<w:color ") < p("<w:u "));
        assert!(p("<w:u ") < p("<w:rPrChange "));

        // Table style: locked/personal* stay before pPr, and pPr < rPr < tblPr < trPr < tcPr < tblStylePr
        let updated_tbl = create_or_update_style(
            &updated,
            &StyleSpec {
                style_id: "TableGrid".to_string(),
                style_type: "table".to_string(),
                size_pt: Some(10.0),
                align: Some(AlignKind::Left),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&updated_tbl).unwrap();
        let tbl_span = find_style_span(&updated_tbl, "TableGrid").unwrap().unwrap();
        let tbl = tbl_span.slice(&updated_tbl);
        let tp = |tag: &str| tbl.find(tag).unwrap();
        assert!(tp("<w:name ") < tp("<w:locked/>"));
        assert!(tp("<w:locked/>") < tp("<w:personal/>"));
        assert!(tp("<w:personal/>") < tp("<w:rsid "));
        assert!(tp("<w:rsid ") < tp("<w:customMeta/>"));
        assert!(tp("<w:customMeta/>") < tp("<w:pPr>"));
        assert!(tp("<w:pPr>") < tp("<w:rPr>"));
        assert!(tp("<w:rPr>") < tp("<w:tblPr>"));
        assert!(tp("<w:tblPr>") < tp("<w:trPr>"));
        assert!(tp("<w:trPr>") < tp("<w:tcPr>"));
        assert!(tp("<w:tcPr>") < tp("<w:tblStylePr "));
    }

    #[test]
    fn apply_paragraph_style_replaces_paired_pstyle_and_guards_ppr_change_and_fallback() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"></w:pStyle><w:jc w:val="center"/></w:pPr><w:r><w:t>Paired</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:pStyle w:val="Old"></w:pStyle></w:pPr></w:pPrChange><w:pStyle w:val="Normal"></w:pStyle></w:pPr><w:r><w:t>Tracked</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:pStyle w:val="FallbackStyle"/></mc:Fallback></mc:AlternateContent></w:pPr><w:r><w:t>Fallback</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let updated = apply_paragraph_style(doc, 0, 3, "BodyText").unwrap();
        verify_well_formed_xml(&updated).unwrap();

        let idx = DocumentIndex::parse(&updated).unwrap();
        let p0 = idx.paragraphs[0].span.slice(&updated);
        assert!(!p0.contains("</w:pStyle>"));
        assert!(
            p0.contains(r#"<w:pPr><w:pStyle w:val="BodyText"/><w:jc w:val="center"/></w:pPr>"#)
        );

        let p1 = idx.paragraphs[1].span.slice(&updated);
        assert!(p1.contains(
            r#"<w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:pStyle w:val="Old"></w:pStyle></w:pPr></w:pPrChange>"#
        ));
        assert!(p1.contains(r#"<w:pStyle w:val="BodyText"/>"#));
        assert!(!p1.contains(r#"<w:pStyle w:val="BodyText"/></w:pStyle>"#));

        let p2 = idx.paragraphs[2].span.slice(&updated);
        assert!(p2.contains(r#"<w:pPr><w:pStyle w:val="BodyText"/><mc:AlternateContent>"#));
        assert!(p2.contains(r#"<mc:Fallback><w:pStyle w:val="FallbackStyle"/></mc:Fallback>"#));
    }
}
