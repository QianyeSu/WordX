use std::collections::{BTreeMap, BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_omml::{compile_latex_to_omml, extract_readable_math, lint_omml};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_attr, escape_xml_text,
    extract_para_style_template, inject_ppr_revision_marker, parse_table_structure,
    space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::footnotes::{NoteKind, list_notes};
use crate::layout::{find_body_bounds, find_body_section_slots};
use crate::merge::{MergePackageRead, MergePackageWrite, find_root_open_tag_span, parse_rels};
use crate::numbering::{
    ListKind, NumberingLookup, ensure_numbering_in_content_types, ensure_numbering_in_rels,
    parse_numbering_lookup, upsert_numbering_definition,
};
use crate::sanitize::{inspect_metadata, resolve_rel_target};
use crate::stats::{
    extract_inline_outline_lvl, infer_heading_level_from_name, parse_styles_heading_levels,
};
use crate::styles::resolve_style_id;
use crate::track::TrackChangeBuilder;

const HYPERLINK_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";

/// Revision visibility mode when exporting `.docx` to GFM Markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MarkdownView {
    #[default]
    Final,
    Original,
    Markup,
}

impl MarkdownView {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "final" => Ok(Self::Final),
            "original" | "orig" => Ok(Self::Original),
            "markup" | "diff" => Ok(Self::Markup),
            other => Err(ReviewError::Edit(format!(
                "unknown markdown view '{other}' (expected final|original|markup)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Final => "final",
            Self::Original => "original",
            Self::Markup => "markup",
        }
    }
}

/// Options controlling `.docx` -> Markdown export.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExportMarkdownOptions {
    pub view: MarkdownView,
    pub frontmatter: bool,
    pub extract_media_prefix: Option<String>,
}

/// Binary media payload extracted alongside exported Markdown.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedMedia {
    pub part_path: String,
    pub rel_path: String,
    pub bytes: Vec<u8>,
}

/// Result returned by [`export_markdown`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportMarkdownResult {
    pub markdown: String,
    pub paragraphs_exported: usize,
    pub tables_exported: usize,
    pub headings_exported: usize,
    pub lists_exported: usize,
    pub math_exported: usize,
    pub footnotes_exported: usize,
    pub media_extracted: Vec<ExtractedMedia>,
}

/// Options controlling Markdown -> OOXML block insertion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendMarkdownOptions {
    pub after: Option<String>,
    pub track_changes: bool,
    pub author: String,
    pub date_iso: Option<String>,
}

impl Default for AppendMarkdownOptions {
    fn default() -> Self {
        Self {
            after: None,
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
        }
    }
}

/// Summary returned by [`append_markdown_to_pkg`] and [`append_markdown_to_doc`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendMarkdownReport {
    pub paragraphs_inserted: usize,
    pub headings_inserted: usize,
    pub lists_inserted: usize,
    pub tables_inserted: usize,
    pub math_blocks_inserted: usize,
    pub track_changes: bool,
    pub numbering_created: bool,
}

#[derive(Debug, Clone)]
enum ExportBlock {
    Heading(u8, String),
    ListItem {
        level: u8,
        ordered: bool,
        num_id: u64,
        text: String,
    },
    DisplayMath(String),
    Paragraph(String),
    Table(String),
}

#[derive(Debug, Clone)]
struct RelMeta {
    target: String,
    external: bool,
}

#[derive(Default, Clone, Copy)]
struct RunProps {
    bold: bool,
    italic: bool,
    strike: bool,
    sup: bool,
    sub: bool,
    code: bool,
}

fn read_attr_val(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                return Some(v.into_owned());
            }
        }
    }
    None
}

fn attr_is_truthy(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match read_attr_val(e, "w:val") {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ),
        None => true,
    }
}

fn is_monospace_font(font: &str) -> bool {
    let f = font.trim().to_ascii_lowercase();
    matches!(
        f.as_str(),
        "consolas"
            | "courier new"
            | "courier"
            | "menlo"
            | "monaco"
            | "fira code"
            | "jetbrains mono"
    )
}

fn yaml_escape(raw: &str) -> String {
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ");
    format!("\"{escaped}\"")
}

fn build_yaml_frontmatter<P: MergePackageRead>(pkg: &P) -> Result<Option<String>, ReviewError> {
    let core_xml = if pkg.has_part("docProps/core.xml") {
        Some(pkg.read_part_string("docProps/core.xml")?)
    } else {
        None
    };
    let app_xml = if pkg.has_part("docProps/app.xml") {
        Some(pkg.read_part_string("docProps/app.xml")?)
    } else {
        None
    };
    if core_xml.is_none() && app_xml.is_none() {
        return Ok(None);
    }
    let meta = inspect_metadata(core_xml.as_deref(), app_xml.as_deref())?;
    let mut lines = Vec::new();
    if let Some(ref t) = meta.title {
        lines.push(format!("title: {}", yaml_escape(t)));
    }
    if let Some(ref c) = meta.creator {
        lines.push(format!("author: {}", yaml_escape(c)));
    }
    if let Some(ref s) = meta.subject {
        lines.push(format!("subject: {}", yaml_escape(s)));
    }
    if let Some(ref k) = meta.keywords {
        lines.push(format!("keywords: {}", yaml_escape(k)));
    }
    if let Some(ref cr) = meta.created {
        lines.push(format!("created: {}", yaml_escape(cr)));
    }
    if let Some(ref m) = meta.modified {
        lines.push(format!("modified: {}", yaml_escape(m)));
    }
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!("---\n{}\n---", lines.join("\n"))))
}

fn format_styled_segment(raw: &str, props: RunProps) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return raw.to_string();
    }
    let lead_len = raw.len() - raw.trim_start().len();
    let trail_len = raw.trim_end().len();
    let lead = &raw[..lead_len];
    let core = &raw[lead_len..trail_len];
    let trail = &raw[trail_len..];

    let mut formatted = if props.code {
        format!("`{core}`")
    } else {
        let mut s = core.to_string();
        if props.bold && props.italic {
            s = format!("***{s}***");
        } else if props.bold {
            s = format!("**{s}**");
        } else if props.italic {
            s = format!("*{s}*");
        }
        if props.strike {
            s = format!("~~{s}~~");
        }
        if props.sup {
            s = format!("^{s}^");
        } else if props.sub {
            s = format!("~{s}~");
        }
        s
    };
    if lead_len > 0 || trail_len < raw.len() {
        formatted = format!("{lead}{formatted}{trail}");
    }
    formatted
}

struct ExportCtx<'a, P: MergePackageRead> {
    pkg: &'a P,
    opts: &'a ExportMarkdownOptions,
    style_headings: &'a HashMap<String, u8>,
    numbering_lookup: &'a NumberingLookup,
    rels_map: &'a HashMap<String, RelMeta>,
    media_seen: BTreeSet<String>,
    media_sink: &'a mut dyn FnMut(&str, &str, &[u8]) -> Result<(), ReviewError>,
    referenced_footnotes: BTreeSet<u64>,
    referenced_endnotes: BTreeSet<u64>,
    math_count: usize,
}

impl<P: MergePackageRead> ExportCtx<'_, P> {
    fn resolve_or_extract_image(&mut self, rid: &str, alt: &str) -> Result<String, ReviewError> {
        let alt_clean = if alt.trim().is_empty() {
            "image"
        } else {
            alt.trim()
        };
        let Some(rel) = self.rels_map.get(rid) else {
            return Ok(format!("![{alt_clean}]({rid})"));
        };
        if rel.external {
            return Ok(format!("![{alt_clean}]({})", rel.target));
        }
        let media_part = resolve_rel_target("word/document.xml", &rel.target);
        let filename = media_part
            .rsplit('/')
            .next()
            .unwrap_or(&rel.target)
            .to_string();
        if let Some(ref prefix) = self.opts.extract_media_prefix {
            let trimmed_prefix = prefix.trim_end_matches('/');
            let rel_path = if trimmed_prefix.is_empty() {
                filename.clone()
            } else {
                format!("{trimmed_prefix}/{filename}")
            };
            if !self.media_seen.contains(&media_part) && self.pkg.has_part(&media_part) {
                let bytes = self.pkg.read_part_bytes(&media_part)?;
                (self.media_sink)(&media_part, &rel_path, &bytes)?;
                self.media_seen.insert(media_part);
            }
            Ok(format!("![{alt_clean}]({rel_path})"))
        } else {
            Ok(format!("![{alt_clean}]({})", rel.target))
        }
    }

    fn render_paragraph(&mut self, para_xml: &str) -> Result<Option<ExportBlock>, ReviewError> {
        let mut style_id: Option<String> = None;
        let mut num_id: Option<u64> = None;
        let mut ilvl: u8 = 0;

        let mut reader = Reader::from_str(para_xml);
        reader.config_mut().trim_text(false);

        let mut ppr_depth = 0usize;
        let mut in_num_pr = false;
        let mut fallback_depth = 0usize;
        let mut txbx_depth = 0usize;
        let mut ins_depth = 0usize;
        let mut del_depth = 0usize;

        let mut in_run = false;
        let mut in_rpr = false;
        let mut cur_rpr = RunProps::default();
        let mut in_wt = false;
        let mut in_del_text = false;
        let mut in_instr = false;
        let mut field_depth = 0usize;
        let mut field_after_sep = false;
        let mut run_fld_begin = false;
        let mut run_fld_sep = false;
        let mut run_fld_end = false;

        let mut math_depth = 0usize;
        let mut math_start = 0usize;
        let mut math_is_display = false;

        let mut in_hyperlink = false;
        let mut hyperlink_target: Option<String> = None;
        let mut hyperlink_buf = String::new();

        let mut drawing_depth = 0usize;
        let mut pending_alt = String::new();
        let mut pending_img_rid: Option<String> = None;

        let mut out = String::new();
        let mut only_display_math = true;
        let mut has_any_display_math = false;
        let mut last_display_latex = String::new();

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
                    if qn.as_ref() == "w:txbxContent" {
                        txbx_depth += 1;
                        continue;
                    }
                    if txbx_depth > 0 {
                        continue;
                    }

                    if math_depth > 0 {
                        math_depth += 1;
                        continue;
                    }

                    match qn.as_ref() {
                        "m:oMathPara" => {
                            math_depth = 1;
                            math_start = ev_start;
                            math_is_display = true;
                        }
                        "m:oMath" => {
                            math_depth = 1;
                            math_start = ev_start;
                            math_is_display = false;
                        }
                        "w:pPr" if !in_run => ppr_depth += 1,
                        "w:pStyle" if ppr_depth > 0 => {
                            style_id = read_attr_val(e, "w:val");
                        }
                        "w:numPr" if ppr_depth > 0 => in_num_pr = true,
                        "w:numId" if in_num_pr => {
                            num_id = read_attr_val(e, "w:val").and_then(|s| s.parse().ok());
                        }
                        "w:ilvl" if in_num_pr => {
                            ilvl = read_attr_val(e, "w:val")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                        }
                        "w:ins" if ppr_depth == 0 => {
                            ins_depth += 1;
                            if self.opts.view == MarkdownView::Markup && ins_depth == 1 {
                                out.push_str("++");
                            }
                        }
                        "w:del" if ppr_depth == 0 => {
                            del_depth += 1;
                            if self.opts.view == MarkdownView::Markup && del_depth == 1 {
                                out.push_str("~~");
                            }
                        }
                        "w:hyperlink" if ppr_depth == 0 => {
                            in_hyperlink = true;
                            hyperlink_buf.clear();
                            let rid = read_attr_val(e, "r:id");
                            let anchor = read_attr_val(e, "w:anchor");
                            hyperlink_target = rid
                                .and_then(|id| self.rels_map.get(&id).map(|m| m.target.clone()))
                                .or_else(|| anchor.map(|a| format!("#{a}")));
                        }
                        "w:r" if ppr_depth == 0 => {
                            in_run = true;
                            cur_rpr = RunProps::default();
                            run_fld_begin = false;
                            run_fld_sep = false;
                            run_fld_end = false;
                        }
                        "w:rPr" if in_run => in_rpr = true,
                        "w:b" if in_rpr => cur_rpr.bold = attr_is_truthy(e),
                        "w:i" if in_rpr => cur_rpr.italic = attr_is_truthy(e),
                        "w:strike" if in_rpr => {
                            if del_depth == 0 || self.opts.view != MarkdownView::Markup {
                                cur_rpr.strike = attr_is_truthy(e);
                            }
                        }
                        "w:rFonts" if in_rpr => {
                            if let Some(f) =
                                read_attr_val(e, "w:ascii").or_else(|| read_attr_val(e, "w:hAnsi"))
                            {
                                if is_monospace_font(&f) {
                                    cur_rpr.code = true;
                                }
                            }
                        }
                        "w:vertAlign" if in_rpr => {
                            if let Some(v) = read_attr_val(e, "w:val") {
                                match v.as_str() {
                                    "superscript" => cur_rpr.sup = true,
                                    "subscript" => cur_rpr.sub = true,
                                    _ => {}
                                }
                            }
                        }
                        "w:drawing" | "w:pict" if in_run => {
                            drawing_depth += 1;
                            pending_alt.clear();
                            pending_img_rid = None;
                        }
                        "wp:docPr" if drawing_depth > 0 => {
                            pending_alt = read_attr_val(e, "descr")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| read_attr_val(e, "name"))
                                .unwrap_or_default();
                        }
                        "a:blip" if drawing_depth > 0 => {
                            pending_img_rid =
                                read_attr_val(e, "r:embed").or_else(|| read_attr_val(e, "r:link"));
                        }
                        "v:imagedata" if drawing_depth > 0 => {
                            pending_img_rid = read_attr_val(e, "r:id");
                        }
                        "w:t" if in_run && drawing_depth == 0 => in_wt = true,
                        "w:delText" if in_run && drawing_depth == 0 => in_del_text = true,
                        "w:instrText" if in_run => in_instr = true,
                        "w:fldChar" if in_run => {
                            if let Some(ft) = read_attr_val(e, "w:fldCharType") {
                                match ft.as_str() {
                                    "begin" => run_fld_begin = true,
                                    "separate" => run_fld_sep = true,
                                    "end" => run_fld_end = true,
                                    _ => {}
                                }
                            }
                        }
                        "w:footnoteReference" if in_run => {
                            if let Some(id) =
                                read_attr_val(e, "w:id").and_then(|s| s.parse::<u64>().ok())
                            {
                                if id > 0 {
                                    self.referenced_footnotes.insert(id);
                                    out.push_str(&format!("[^{id}]"));
                                    only_display_math = false;
                                }
                            }
                        }
                        "w:endnoteReference" if in_run => {
                            if let Some(id) =
                                read_attr_val(e, "w:id").and_then(|s| s.parse::<u64>().ok())
                            {
                                if id > 0 {
                                    self.referenced_endnotes.insert(id);
                                    out.push_str(&format!("[^e{id}]"));
                                    only_display_math = false;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth > 0 || txbx_depth > 0 || math_depth > 0 {
                        continue;
                    }
                    match e.name().as_ref() {
                        "w:pStyle" if ppr_depth > 0 => style_id = read_attr_val(e, "w:val"),
                        "w:numId" if in_num_pr => {
                            num_id = read_attr_val(e, "w:val").and_then(|s| s.parse().ok());
                        }
                        "w:ilvl" if in_num_pr => {
                            ilvl = read_attr_val(e, "w:val")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                        }
                        "w:b" if in_rpr => cur_rpr.bold = attr_is_truthy(e),
                        "w:i" if in_rpr => cur_rpr.italic = attr_is_truthy(e),
                        "w:strike" if in_rpr => {
                            if del_depth == 0 || self.opts.view != MarkdownView::Markup {
                                cur_rpr.strike = attr_is_truthy(e);
                            }
                        }
                        "w:rFonts" if in_rpr => {
                            if let Some(f) =
                                read_attr_val(e, "w:ascii").or_else(|| read_attr_val(e, "w:hAnsi"))
                            {
                                if is_monospace_font(&f) {
                                    cur_rpr.code = true;
                                }
                            }
                        }
                        "w:vertAlign" if in_rpr => {
                            if let Some(v) = read_attr_val(e, "w:val") {
                                match v.as_str() {
                                    "superscript" => cur_rpr.sup = true,
                                    "subscript" => cur_rpr.sub = true,
                                    _ => {}
                                }
                            }
                        }
                        "wp:docPr" if drawing_depth > 0 => {
                            pending_alt = read_attr_val(e, "descr")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| read_attr_val(e, "name"))
                                .unwrap_or_default();
                        }
                        "a:blip" if drawing_depth > 0 => {
                            pending_img_rid =
                                read_attr_val(e, "r:embed").or_else(|| read_attr_val(e, "r:link"));
                        }
                        "v:imagedata" if drawing_depth > 0 => {
                            pending_img_rid = read_attr_val(e, "r:id");
                        }
                        "w:fldChar" if in_run => {
                            if let Some(ft) = read_attr_val(e, "w:fldCharType") {
                                match ft.as_str() {
                                    "begin" => run_fld_begin = true,
                                    "separate" => run_fld_sep = true,
                                    "end" => run_fld_end = true,
                                    _ => {}
                                }
                            }
                        }
                        "w:footnoteReference" if in_run => {
                            if let Some(id) =
                                read_attr_val(e, "w:id").and_then(|s| s.parse::<u64>().ok())
                            {
                                if id > 0 {
                                    self.referenced_footnotes.insert(id);
                                    out.push_str(&format!("[^{id}]"));
                                    only_display_math = false;
                                }
                            }
                        }
                        "w:endnoteReference" if in_run => {
                            if let Some(id) =
                                read_attr_val(e, "w:id").and_then(|s| s.parse::<u64>().ok())
                            {
                                if id > 0 {
                                    self.referenced_endnotes.insert(id);
                                    out.push_str(&format!("[^e{id}]"));
                                    only_display_math = false;
                                }
                            }
                        }
                        "w:tab" if in_run => {
                            if del_depth == 0 || self.opts.view != MarkdownView::Final {
                                out.push(' ');
                            }
                        }
                        "w:br" | "w:cr" if in_run => {
                            let is_page = read_attr_val(e, "w:type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("page"));
                            if !is_page && (del_depth == 0 || self.opts.view != MarkdownView::Final)
                            {
                                out.push_str("  \n");
                            }
                        }
                        _ => {}
                    }
                }
                Event::Text(ref e) => {
                    if fallback_depth > 0 || txbx_depth > 0 || math_depth > 0 {
                        continue;
                    }
                    if in_instr || (field_depth > 0 && !field_after_sep) {
                        continue;
                    }
                    let visible = match self.opts.view {
                        MarkdownView::Final => del_depth == 0 && in_wt,
                        MarkdownView::Original => ins_depth == 0 && (in_wt || in_del_text),
                        MarkdownView::Markup => in_wt || in_del_text,
                    };
                    if !visible {
                        continue;
                    }
                    let s = e.xml10_content();
                    if !s.trim().is_empty() {
                        only_display_math = false;
                    }
                    if in_hyperlink {
                        hyperlink_buf.push_str(&s);
                    } else {
                        out.push_str(&format_styled_segment(&s, cur_rpr));
                    }
                }
                Event::GeneralRef(ref e) => {
                    if fallback_depth > 0 || txbx_depth > 0 || math_depth > 0 {
                        continue;
                    }
                    if in_instr || (field_depth > 0 && !field_after_sep) {
                        continue;
                    }
                    let visible = match self.opts.view {
                        MarkdownView::Final => del_depth == 0 && in_wt,
                        MarkdownView::Original => ins_depth == 0 && (in_wt || in_del_text),
                        MarkdownView::Markup => in_wt || in_del_text,
                    };
                    if !visible {
                        continue;
                    }
                    if let Ok(s) = wordx_span::decode_general_ref(e) {
                        if !s.trim().is_empty() {
                            only_display_math = false;
                        }
                        if in_hyperlink {
                            hyperlink_buf.push_str(&s);
                        } else {
                            out.push_str(&format_styled_segment(&s, cur_rpr));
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
                    if qn.as_ref() == "w:txbxContent" {
                        txbx_depth = txbx_depth.saturating_sub(1);
                        continue;
                    }
                    if txbx_depth > 0 {
                        continue;
                    }
                    if math_depth > 0 {
                        math_depth -= 1;
                        if math_depth == 0 {
                            let omml = &para_xml[math_start..ev_end];
                            let readable = extract_readable_math(omml).trim().to_string();
                            self.math_count += 1;
                            if math_is_display {
                                has_any_display_math = true;
                                last_display_latex = readable.clone();
                                out.push_str(&format!("$${readable}$$"));
                            } else {
                                only_display_math = false;
                                out.push_str(&format!("${readable}$"));
                            }
                        }
                        continue;
                    }

                    match qn.as_ref() {
                        "w:pPr" if !in_run => {
                            ppr_depth = ppr_depth.saturating_sub(1);
                            in_num_pr = false;
                        }
                        "w:numPr" => in_num_pr = false,
                        "w:ins" if ppr_depth == 0 => {
                            if self.opts.view == MarkdownView::Markup && ins_depth == 1 {
                                out.push_str("++");
                            }
                            ins_depth = ins_depth.saturating_sub(1);
                        }
                        "w:del" if ppr_depth == 0 => {
                            if self.opts.view == MarkdownView::Markup && del_depth == 1 {
                                out.push_str("~~");
                            }
                            del_depth = del_depth.saturating_sub(1);
                        }
                        "w:hyperlink" if ppr_depth == 0 => {
                            in_hyperlink = false;
                            only_display_math = false;
                            let link_md = match hyperlink_target.take() {
                                Some(tgt) => format!("[{hyperlink_buf}]({tgt})"),
                                None => hyperlink_buf.clone(),
                            };
                            out.push_str(&link_md);
                            hyperlink_buf.clear();
                        }
                        "w:r" if in_run => {
                            if run_fld_begin {
                                field_depth += 1;
                                field_after_sep = false;
                            }
                            if run_fld_sep && field_depth > 0 {
                                field_after_sep = true;
                            }
                            if run_fld_end && field_depth > 0 {
                                field_depth -= 1;
                                field_after_sep = false;
                            }
                            in_run = false;
                            in_rpr = false;
                            in_wt = false;
                            in_del_text = false;
                            in_instr = false;
                        }
                        "w:rPr" => in_rpr = false,
                        "w:drawing" | "w:pict" if drawing_depth > 0 => {
                            drawing_depth -= 1;
                            if drawing_depth == 0 {
                                if let Some(rid) = pending_img_rid.take() {
                                    let img_md =
                                        self.resolve_or_extract_image(&rid, &pending_alt)?;
                                    out.push_str(&img_md);
                                    only_display_math = false;
                                }
                                pending_alt.clear();
                            }
                        }
                        "w:t" => in_wt = false,
                        "w:delText" => in_del_text = false,
                        "w:instrText" => in_instr = false,
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }

        if has_any_display_math && only_display_math && !last_display_latex.is_empty() {
            return Ok(Some(ExportBlock::DisplayMath(last_display_latex)));
        }

        // Heading detection: outlineLvl -> styles.xml -> styleId alias heuristic.
        let inline_lvl = extract_inline_outline_lvl(para_xml).map(|v| v + 1);
        let style_lvl = style_id.as_deref().and_then(|sid| {
            self.style_headings
                .get(sid)
                .copied()
                .or_else(|| infer_heading_level_from_name(sid))
        });
        if let Some(lvl) = inline_lvl.or(style_lvl) {
            return Ok(Some(ExportBlock::Heading(
                lvl.clamp(1, 6),
                trimmed.to_string(),
            )));
        }

        if let Some(nid) = num_id.filter(|&id| id > 0) {
            let fmt = self
                .numbering_lookup
                .num_to_abstract
                .get(&nid)
                .and_then(|aid| self.numbering_lookup.abstract_lvl_fmt.get(&(*aid, ilvl)))
                .map(|s| s.to_ascii_lowercase());
            let ordered = fmt.as_deref().is_some_and(|f| {
                matches!(
                    f,
                    "decimal"
                        | "decimalzero"
                        | "lowerletter"
                        | "upperletter"
                        | "lowerroman"
                        | "upperroman"
                )
            });
            return Ok(Some(ExportBlock::ListItem {
                level: ilvl,
                ordered,
                num_id: nid,
                text: trimmed.to_string(),
            }));
        }

        Ok(Some(ExportBlock::Paragraph(trimmed.to_string())))
    }
}

fn render_table_markdown(doc_xml: &str, tbl_span: ByteSpan) -> Result<Option<String>, ReviewError> {
    let rows = parse_table_structure(doc_xml, tbl_span)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let col_count = rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.grid_span.max(1)).sum::<usize>())
        .max()
        .unwrap_or(0);
    if col_count == 0 {
        return Ok(None);
    }

    let sanitize_cell = |s: &str| -> String {
        s.trim()
            .replace('|', "\\|")
            .replace("\r\n", "<br>")
            .replace('\n', "<br>")
    };

    let mut lines = Vec::with_capacity(rows.len() + 1);
    for (r_idx, r) in rows.iter().enumerate() {
        let mut cols = Vec::with_capacity(col_count);
        for c in &r.cells {
            let txt = sanitize_cell(&c.text);
            cols.push(txt);
            for _ in 1..c.grid_span {
                cols.push(String::new());
            }
        }
        while cols.len() < col_count {
            cols.push(String::new());
        }
        lines.push(format!("| {} |", cols.join(" | ")));
        if r_idx == 0 {
            let sep: Vec<&str> = vec!["---"; col_count];
            lines.push(format!("| {} |", sep.join(" | ")));
        }
    }
    Ok(Some(lines.join("\n")))
}

/// Exports a `.docx` package into clean GitHub-Flavored Markdown (GFM) preserving headings,
/// nested bullet/numbered lists, pipe tables, `$...$` / `$$...$$` OMML math, hyperlinks,
/// footnotes/endnotes, revision views (`final`/`original`/`markup`), optional YAML frontmatter,
/// and streaming extracted `word/media/*` assets directly to `media_sink` without buffering
/// payloads in [`ExportMarkdownResult::media_extracted`].
pub fn export_markdown_with_media_sink<P: MergePackageRead>(
    pkg: &P,
    opts: &ExportMarkdownOptions,
    media_sink: &mut dyn FnMut(&str, &[u8]) -> Result<(), ReviewError>,
) -> Result<ExportMarkdownResult, ReviewError> {
    export_markdown_impl(pkg, opts, &mut |_part_path, rel_path, bytes| {
        media_sink(rel_path, bytes)
    })
}

/// Exports a `.docx` package into clean GitHub-Flavored Markdown (GFM) preserving headings,
/// nested bullet/numbered lists, pipe tables, `$...$` / `$$...$$` OMML math, hyperlinks,
/// footnotes/endnotes, revision views (`final`/`original`/`markup`), optional YAML frontmatter,
/// and extracted `word/media/*` assets.
pub fn export_markdown<P: MergePackageRead>(
    pkg: &P,
    opts: &ExportMarkdownOptions,
) -> Result<ExportMarkdownResult, ReviewError> {
    let mut media_by_part: BTreeMap<String, ExtractedMedia> = BTreeMap::new();
    let mut res = export_markdown_impl(pkg, opts, &mut |part_path, rel_path, bytes| {
        media_by_part.insert(
            part_path.to_string(),
            ExtractedMedia {
                part_path: part_path.to_string(),
                rel_path: rel_path.to_string(),
                bytes: bytes.to_vec(),
            },
        );
        Ok(())
    })?;
    res.media_extracted = media_by_part.into_values().collect();
    Ok(res)
}

fn export_markdown_impl<P: MergePackageRead>(
    pkg: &P,
    opts: &ExportMarkdownOptions,
    media_sink: &mut dyn FnMut(&str, &str, &[u8]) -> Result<(), ReviewError>,
) -> Result<ExportMarkdownResult, ReviewError> {
    let doc_xml = pkg.read_part_string("word/document.xml")?;
    let _ = DocumentIndex::parse(&doc_xml)?;

    let style_headings = if pkg.has_part("word/styles.xml") {
        parse_styles_heading_levels(&pkg.read_part_string("word/styles.xml")?)
    } else {
        HashMap::new()
    };
    let numbering_lookup = if pkg.has_part("word/numbering.xml") {
        parse_numbering_lookup(&pkg.read_part_string("word/numbering.xml")?)?
    } else {
        NumberingLookup::default()
    };
    let mut rels_map = HashMap::new();
    if pkg.has_part("word/_rels/document.xml.rels") {
        for r in parse_rels(&pkg.read_part_string("word/_rels/document.xml.rels")?)? {
            let external = r
                .target_mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("External"));
            rels_map.insert(
                r.id,
                RelMeta {
                    target: r.target,
                    external,
                },
            );
        }
    }

    let (body_open_end, body_close_start) = find_body_bounds(&doc_xml).ok_or_else(|| {
        ReviewError::Xml("missing <w:body>...</w:body> in word/document.xml".to_string())
    })?;

    // Collect top-level <w:p> and <w:tbl> spans (unwrapping body-level <w:sdtContent> containers).
    let mut top_spans: Vec<(bool, ByteSpan)> = Vec::new();
    let body_slice = &doc_xml[body_open_end..body_close_start];
    let mut reader = Reader::from_str(body_slice);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut sdt_depth = 0usize;
    let mut active_kind: Option<bool> = None; // false = p, true = tbl
    let mut active_start = 0usize;
    let mut active_depth = 0usize;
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
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if active_kind.is_some() {
                    active_depth += 1;
                    continue;
                }
                if depth == sdt_depth {
                    match qn.as_ref() {
                        "w:sdt" | "w:sdtContent" => {
                            sdt_depth += 1;
                            depth += 1;
                            continue;
                        }
                        "w:p" => {
                            active_kind = Some(false);
                            active_start = body_open_end + ev_start;
                            active_depth = 1;
                            continue;
                        }
                        "w:tbl" => {
                            active_kind = Some(true);
                            active_start = body_open_end + ev_start;
                            active_depth = 1;
                            continue;
                        }
                        _ => {}
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || active_kind.is_some() {
                    continue;
                }
                if depth == sdt_depth && e.name().as_ref() == "w:p" {
                    top_spans.push((
                        false,
                        ByteSpan {
                            start: body_open_end + ev_start,
                            end: body_open_end + ev_end,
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
                if let Some(is_tbl) = active_kind {
                    active_depth -= 1;
                    if active_depth == 0 {
                        top_spans.push((
                            is_tbl,
                            ByteSpan {
                                start: active_start,
                                end: body_open_end + ev_end,
                            },
                        ));
                        active_kind = None;
                    }
                    continue;
                }
                if matches!(qn.as_ref(), "w:sdt" | "w:sdtContent") && sdt_depth > 0 {
                    sdt_depth -= 1;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let mut ctx = ExportCtx {
        pkg,
        opts,
        style_headings: &style_headings,
        numbering_lookup: &numbering_lookup,
        rels_map: &rels_map,
        media_seen: BTreeSet::new(),
        media_sink,
        referenced_footnotes: BTreeSet::new(),
        referenced_endnotes: BTreeSet::new(),
        math_count: 0,
    };

    let mut blocks = Vec::new();
    let mut paragraphs_exported = 0usize;
    let mut tables_exported = 0usize;
    let mut headings_exported = 0usize;
    let mut lists_exported = 0usize;

    for (is_tbl, span) in top_spans {
        if is_tbl {
            if let Some(tbl_md) = render_table_markdown(&doc_xml, span)? {
                tables_exported += 1;
                blocks.push(ExportBlock::Table(tbl_md));
            }
        } else if let Some(blk) = ctx.render_paragraph(span.slice(&doc_xml))? {
            match &blk {
                ExportBlock::Heading(_, _) => headings_exported += 1,
                ExportBlock::ListItem { .. } => lists_exported += 1,
                ExportBlock::Paragraph(_) | ExportBlock::DisplayMath(_) => paragraphs_exported += 1,
                ExportBlock::Table(_) => {}
            }
            blocks.push(blk);
        }
    }

    let mut sections: Vec<String> = Vec::new();
    if opts.frontmatter {
        if let Some(fm) = build_yaml_frontmatter(pkg)? {
            sections.push(fm);
        }
    }

    let mut list_counters: HashMap<(u64, u8), usize> = HashMap::new();
    let mut i = 0usize;
    while i < blocks.len() {
        match &blocks[i] {
            ExportBlock::Heading(lvl, txt) => {
                sections.push(format!("{} {txt}", "#".repeat(*lvl as usize)));
                i += 1;
            }
            ExportBlock::DisplayMath(latex) => {
                sections.push(format!("$$\n{latex}\n$$"));
                i += 1;
            }
            ExportBlock::Paragraph(txt) | ExportBlock::Table(txt) => {
                sections.push(txt.clone());
                i += 1;
            }
            ExportBlock::ListItem { .. } => {
                let mut lines = Vec::new();
                while i < blocks.len() {
                    if let ExportBlock::ListItem {
                        level,
                        ordered,
                        num_id,
                        text,
                    } = &blocks[i]
                    {
                        let indent = "  ".repeat(*level as usize);
                        if *ordered {
                            let cnt = list_counters.entry((*num_id, *level)).or_insert(0);
                            *cnt += 1;
                            lines.push(format!("{indent}{cnt}. {text}"));
                        } else {
                            lines.push(format!("{indent}- {text}"));
                        }
                        i += 1;
                    } else {
                        break;
                    }
                }
                sections.push(lines.join("\n"));
            }
        }
    }

    let mut footnote_defs = Vec::new();
    let mut footnotes_exported = 0usize;
    if !ctx.referenced_footnotes.is_empty() && pkg.has_part("word/footnotes.xml") {
        let fn_xml = pkg.read_part_string("word/footnotes.xml")?;
        for note in list_notes(&fn_xml, &doc_xml, NoteKind::Footnote)? {
            if ctx.referenced_footnotes.contains(&note.id) {
                footnotes_exported += 1;
                footnote_defs.push(format!("[^{}]: {}", note.id, note.text.replace('\n', " ")));
            }
        }
    }
    if !ctx.referenced_endnotes.is_empty() && pkg.has_part("word/endnotes.xml") {
        let en_xml = pkg.read_part_string("word/endnotes.xml")?;
        for note in list_notes(&en_xml, &doc_xml, NoteKind::Endnote)? {
            if ctx.referenced_endnotes.contains(&note.id) {
                footnotes_exported += 1;
                footnote_defs.push(format!("[^e{}]: {}", note.id, note.text.replace('\n', " ")));
            }
        }
    }
    if !footnote_defs.is_empty() {
        sections.push(footnote_defs.join("\n"));
    }

    let mut markdown = sections.join("\n\n");
    if !markdown.is_empty() {
        markdown.push('\n');
    }

    Ok(ExportMarkdownResult {
        markdown,
        paragraphs_exported,
        tables_exported,
        headings_exported,
        lists_exported,
        math_exported: ctx.math_count,
        footnotes_exported,
        media_extracted: Vec::new(),
    })
}

// ---------- Markdown -> OOXML blocks & PatchSet appending ----------

#[derive(Debug, Clone)]
enum MdBlock {
    Heading {
        level: u8,
        text: String,
    },
    DisplayMath {
        latex: String,
    },
    CodeBlock {
        lines: Vec<String>,
    },
    ListItem {
        ordered: bool,
        level: u8,
        text: String,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
    Blockquote {
        depth: u8,
        text: String,
    },
    HorizontalRule,
    Paragraph {
        text: String,
    },
}

#[derive(Debug, Clone)]
enum MdInline {
    Text {
        text: String,
        bold: bool,
        italic: bool,
        strike: bool,
        sup: bool,
        sub: bool,
        code: bool,
    },
    Link {
        label: String,
        url: String,
    },
    Image {
        alt: String,
        url: String,
    },
    Math(String),
}

fn parse_md_blocks(input: &str) -> Vec<MdBlock> {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block ```
        if trimmed.starts_with("```") {
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                code_lines.push(lines[i].to_string());
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock { lines: code_lines });
            continue;
        }

        // Display math block $$...$$
        if trimmed.starts_with("$$") {
            if trimmed.len() > 4 && trimmed.ends_with("$$") {
                let latex = trimmed[2..trimmed.len() - 2].trim().to_string();
                blocks.push(MdBlock::DisplayMath { latex });
                i += 1;
                continue;
            }
            let mut math_lines = Vec::new();
            let first_rest = trimmed[2..].trim();
            if !first_rest.is_empty() {
                math_lines.push(first_rest.to_string());
            }
            i += 1;
            while i < lines.len() {
                let lt = lines[i].trim();
                if let Some(before) = lt.strip_suffix("$$") {
                    if !before.trim().is_empty() {
                        math_lines.push(before.trim().to_string());
                    }
                    i += 1;
                    break;
                }
                math_lines.push(lt.to_string());
                i += 1;
            }
            blocks.push(MdBlock::DisplayMath {
                latex: math_lines.join("\n"),
            });
            continue;
        }

        // ATX Heading #..######
        if let Some((lvl, heading_txt)) = parse_atx_heading(trimmed) {
            blocks.push(MdBlock::Heading {
                level: lvl,
                text: heading_txt.to_string(),
            });
            i += 1;
            continue;
        }

        // Horizontal rule (---, ***, ___) — check before list lines so `- - -` isn't treated as a bullet
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::HorizontalRule);
            i += 1;
            continue;
        }

        // Blockquote > ...
        if let Some((depth, first_txt)) = parse_blockquote_line(trimmed) {
            let mut quote_lines = Vec::new();
            if !first_txt.is_empty() {
                quote_lines.push(first_txt.to_string());
            }
            i += 1;
            while i < lines.len() {
                let nt = lines[i].trim();
                let Some((next_depth, next_txt)) = parse_blockquote_line(nt) else {
                    break;
                };
                if next_txt.is_empty() || next_depth != depth {
                    if next_txt.is_empty() {
                        i += 1;
                    }
                    break;
                }
                quote_lines.push(next_txt.to_string());
                i += 1;
            }
            if !quote_lines.is_empty() {
                blocks.push(MdBlock::Blockquote {
                    depth,
                    text: quote_lines.join(" "),
                });
            }
            continue;
        }

        // GFM Pipe Table (header row + | --- | separator)
        if trimmed.starts_with('|') && i + 1 < lines.len() && is_pipe_separator(lines[i + 1].trim())
        {
            let mut rows = Vec::new();
            rows.push(split_pipe_row(trimmed));
            i += 2; // skip separator line
            while i < lines.len() {
                let row_t = lines[i].trim();
                if row_t.is_empty() || !row_t.starts_with('|') {
                    break;
                }
                rows.push(split_pipe_row(row_t));
                i += 1;
            }
            blocks.push(MdBlock::Table { rows });
            continue;
        }

        // Bullet / Ordered list item
        if let Some((ordered, level, item_txt)) = parse_list_line(line) {
            blocks.push(MdBlock::ListItem {
                ordered,
                level,
                text: item_txt.to_string(),
            });
            i += 1;
            continue;
        }

        // Normal paragraph: coalesce consecutive non-blank non-block lines.
        let mut para_lines = vec![trimmed.to_string()];
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            let nt = next.trim();
            if nt.is_empty()
                || nt.starts_with("```")
                || nt.starts_with("$$")
                || parse_atx_heading(nt).is_some()
                || is_horizontal_rule(nt)
                || parse_blockquote_line(nt).is_some()
                || parse_list_line(next).is_some()
                || (nt.starts_with('|')
                    && i + 1 < lines.len()
                    && is_pipe_separator(lines[i + 1].trim()))
            {
                break;
            }
            para_lines.push(nt.to_string());
            i += 1;
        }
        blocks.push(MdBlock::Paragraph {
            text: para_lines.join(" "),
        });
    }

    blocks
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        match ch {
            ' ' | '\t' => {}
            '-' | '*' | '_' => {
                if let Some(m) = marker {
                    if m != ch {
                        return false;
                    }
                } else {
                    marker = Some(ch);
                }
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

fn parse_blockquote_line(trimmed: &str) -> Option<(u8, &str)> {
    let mut rest = trimmed;
    let mut depth = 0u8;
    while let Some(after) = rest.strip_prefix('>') {
        depth = depth.saturating_add(1);
        rest = after.strip_prefix(' ').unwrap_or(after).trim_start();
    }
    if depth == 0 {
        None
    } else {
        Some((depth.min(8), rest.trim_end()))
    }
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some((hashes as u8, rest.trim()));
        }
    }
    None
}

fn is_pipe_separator(line: &str) -> bool {
    if !line.starts_with('|') {
        return false;
    }
    let cells = split_pipe_row(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && t.contains('-')
        })
}

fn split_pipe_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if next == '|' {
                    cur.push('|');
                    chars.next();
                    continue;
                }
            }
        }
        if c == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_list_line(line: &str) -> Option<(bool, u8, &str)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    let level = ((leading_spaces / 2) as u8).min(8);
    let rest = &line[leading_spaces..];
    for bullet in ["- ", "* ", "+ "] {
        if let Some(after) = rest.strip_prefix(bullet) {
            return Some((false, level, after.trim()));
        }
    }
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let after_digits = &rest[digits..];
        if let Some(after_dot) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
        {
            return Some((true, level, after_dot.trim()));
        }
    }
    None
}

fn parse_md_inline(input: &str) -> Vec<MdInline> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut i = 0usize;

    let flush = |plain: &mut String, out: &mut Vec<MdInline>| {
        if !plain.is_empty() {
            out.push(MdInline::Text {
                text: std::mem::take(plain),
                bold: false,
                italic: false,
                strike: false,
                sup: false,
                sub: false,
                code: false,
            });
        }
    };

    while i < chars.len() {
        let c = chars[i];
        if c == '\\'
            && i + 1 < chars.len()
            && matches!(
                chars[i + 1],
                '$' | '*' | '^' | '~' | '`' | '[' | ']' | '!' | '\\'
            )
        {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '`' {
            if let Some(rel) = find_closing(&chars[i + 1..], '`') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: false,
                    italic: false,
                    strike: false,
                    sup: false,
                    sub: false,
                    code: true,
                });
                i = i + 1 + rel + 1;
                continue;
            }
        }
        if c == '$' {
            if let Some(rel) = find_closing(&chars[i + 1..], '$') {
                flush(&mut plain, &mut out);
                let latex: String = chars[i + 1..i + 1 + rel].iter().collect();
                out.push(MdInline::Math(latex));
                i = i + 1 + rel + 1;
                continue;
            }
        }
        if c == '!' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if let Some(close_bracket) = find_closing(&chars[i + 2..], ']') {
                let after_b = i + 2 + close_bracket + 1;
                if after_b < chars.len() && chars[after_b] == '(' {
                    if let Some(close_paren) = find_closing(&chars[after_b + 1..], ')') {
                        flush(&mut plain, &mut out);
                        let alt: String = chars[i + 2..i + 2 + close_bracket].iter().collect();
                        let url: String = chars[after_b + 1..after_b + 1 + close_paren]
                            .iter()
                            .collect();
                        out.push(MdInline::Image { alt, url });
                        i = after_b + 1 + close_paren + 1;
                        continue;
                    }
                }
            }
        }
        if c == '[' {
            if let Some(close_bracket) = find_closing(&chars[i + 1..], ']') {
                let after_b = i + 1 + close_bracket + 1;
                if after_b < chars.len() && chars[after_b] == '(' {
                    if let Some(close_paren) = find_closing(&chars[after_b + 1..], ')') {
                        flush(&mut plain, &mut out);
                        let label: String = chars[i + 1..i + 1 + close_bracket].iter().collect();
                        let url: String = chars[after_b + 1..after_b + 1 + close_paren]
                            .iter()
                            .collect();
                        out.push(MdInline::Link { label, url });
                        i = after_b + 1 + close_paren + 1;
                        continue;
                    }
                }
            }
        }
        if c == '*' && i + 2 < chars.len() && chars[i + 1] == '*' && chars[i + 2] == '*' {
            if let Some(rel) = find_closing_triple(&chars[i + 3..], '*') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 3..i + 3 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: true,
                    italic: true,
                    strike: false,
                    sup: false,
                    sub: false,
                    code: false,
                });
                i = i + 3 + rel + 3;
                continue;
            }
        }
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if let Some(rel) = find_closing_double(&chars[i + 2..], '*') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 2..i + 2 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: true,
                    italic: false,
                    strike: false,
                    sup: false,
                    sub: false,
                    code: false,
                });
                i = i + 2 + rel + 2;
                continue;
            }
        }
        if c == '*' {
            if let Some(rel) = find_closing(&chars[i + 1..], '*') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: false,
                    italic: true,
                    strike: false,
                    sup: false,
                    sub: false,
                    code: false,
                });
                i = i + 1 + rel + 1;
                continue;
            }
        }
        if c == '^' {
            if let Some(rel) = find_closing(&chars[i + 1..], '^') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: false,
                    italic: false,
                    strike: false,
                    sup: true,
                    sub: false,
                    code: false,
                });
                i = i + 1 + rel + 1;
                continue;
            }
        }
        if c == '~' && i + 1 < chars.len() && chars[i + 1] == '~' {
            if let Some(rel) = find_closing_double(&chars[i + 2..], '~') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 2..i + 2 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: false,
                    italic: false,
                    strike: true,
                    sup: false,
                    sub: false,
                    code: false,
                });
                i = i + 2 + rel + 2;
                continue;
            }
        }
        if c == '~' && !(i + 1 < chars.len() && chars[i + 1] == '~') {
            if let Some(rel) = find_closing(&chars[i + 1..], '~') {
                flush(&mut plain, &mut out);
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                out.push(MdInline::Text {
                    text: inner,
                    bold: false,
                    italic: false,
                    strike: false,
                    sup: false,
                    sub: true,
                    code: false,
                });
                i = i + 1 + rel + 1;
                continue;
            }
        }
        plain.push(c);
        i += 1;
    }
    flush(&mut plain, &mut out);
    out
}

fn find_closing(slice: &[char], delim: char) -> Option<usize> {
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
        if slice[i] == '\\' {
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

fn find_closing_triple(slice: &[char], delim: char) -> Option<usize> {
    let mut i = 0;
    while i + 2 < slice.len() {
        if slice[i] == '\\' {
            i += 2;
            continue;
        }
        if slice[i] == delim && slice[i + 1] == delim && slice[i + 2] == delim {
            return Some(i);
        }
        i += 1;
    }
    None
}

struct LinkCollector<'a> {
    next_rid: usize,
    new_rels: &'a mut Vec<String>,
}

fn inject_strike_into_rpr(rpr: &str) -> String {
    if rpr.contains("<w:strike") {
        return rpr.to_string();
    }
    for anchor in [
        "<w:color",
        "<w:highlight",
        "<w:sz",
        "<w:vertAlign",
        "</w:rPr>",
    ] {
        if let Some(pos) = rpr.find(anchor) {
            let mut out = String::with_capacity(rpr.len() + "<w:strike/>".len());
            out.push_str(&rpr[..pos]);
            out.push_str("<w:strike/>");
            out.push_str(&rpr[pos..]);
            return out;
        }
    }
    rpr.to_string()
}

fn is_http_url(url: &str) -> bool {
    let u = url.trim();
    u.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || u.get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn compile_md_inline_to_ooxml(
    text: &str,
    base_style: &RunStyle,
    mut track: Option<&mut TrackChangeBuilder>,
    mut links: Option<&mut LinkCollector<'_>>,
) -> Result<String, ReviewError> {
    let pieces = parse_md_inline(text);
    let mut out = String::new();
    let mut buf = String::new();

    let flush_buf = |buf: &mut String,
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

    for piece in pieces {
        match piece {
            MdInline::Text {
                text,
                bold,
                italic,
                strike,
                sup,
                sub,
                code,
            } => {
                if text.is_empty() {
                    continue;
                }
                let mut rb = RunBuilder::from_style(&text, base_style)
                    .bold(bold)
                    .italic(italic)
                    .superscript(sup)
                    .subscript(sub);
                if code {
                    rb.font = "Courier New".to_string();
                    rb.east_asia_font = None;
                }
                if strike {
                    let rpr = inject_strike_into_rpr(&rb.build_rpr_xml());
                    let sp = space_preserve_attr(&text);
                    let esc = escape_xml_text(&text);
                    buf.push_str(&format!("<w:r>{rpr}<w:t{sp}>{esc}</w:t></w:r>"));
                } else {
                    buf.push_str(&rb.build_xml());
                }
            }
            MdInline::Math(latex) => {
                flush_buf(&mut buf, &mut out, &mut track)?;
                let omml = compile_latex_to_omml(&latex, false).map_err(|e| {
                    ReviewError::Edit(format!("invalid inline math '{latex}': {e}"))
                })?;
                let issues = lint_omml(&omml);
                if !issues.is_empty() {
                    return Err(ReviewError::Edit(format!(
                        "inline math '{latex}' failed OMML lint: {}",
                        issues[0].message
                    )));
                }
                out.push_str(&omml);
            }
            MdInline::Link { label, url } => {
                let mut rb = RunBuilder::from_style(&label, base_style).color("0563C1");
                rb.east_asia_font = base_style.east_asia_font.clone();
                let mut rpr = rb.build_rpr_xml();
                rpr = rpr.replacen("</w:rPr>", r#"<w:u w:val="single"/></w:rPr>"#, 1);
                let sp = space_preserve_attr(&label);
                let esc_lbl = escape_xml_text(&label);
                let run_xml = format!("<w:r>{rpr}<w:t{sp}>{esc_lbl}</w:t></w:r>");
                if let Some(ref mut lc) = links {
                    if let Some(anchor) = url.strip_prefix('#') {
                        flush_buf(&mut buf, &mut out, &mut track)?;
                        let wrapped = match track.as_deref_mut() {
                            Some(tb) => tb.wrap_insertion(&run_xml)?,
                            None => run_xml,
                        };
                        out.push_str(&format!(
                            r#"<w:hyperlink w:anchor="{}">{wrapped}</w:hyperlink>"#,
                            escape_xml_attr(anchor)
                        ));
                    } else {
                        flush_buf(&mut buf, &mut out, &mut track)?;
                        lc.next_rid += 1;
                        let rid = format!("rId{}", lc.next_rid);
                        lc.new_rels.push(format!(
                            r#"<Relationship Id="{}" Type="{HYPERLINK_REL_TYPE}" Target="{}" TargetMode="External"/>"#,
                            escape_xml_attr(&rid),
                            escape_xml_attr(&url),
                        ));
                        let wrapped = match track.as_deref_mut() {
                            Some(tb) => tb.wrap_insertion(&run_xml)?,
                            None => run_xml,
                        };
                        out.push_str(&format!(
                            r#"<w:hyperlink r:id="{}">{wrapped}</w:hyperlink>"#,
                            escape_xml_attr(&rid)
                        ));
                    }
                } else {
                    buf.push_str(&run_xml);
                }
            }
            MdInline::Image { alt, url } => {
                let alt_trimmed = alt.trim();
                let url_trimmed = url.trim();
                // Never read arbitrary local files from disk here so Markdown cannot bypass McpSandbox.
                if is_http_url(url_trimmed) {
                    if let Some(ref mut lc) = links {
                        let label = if alt_trimmed.is_empty() {
                            format!("[Image: {url_trimmed}]")
                        } else {
                            format!("[Image: {alt_trimmed}]")
                        };
                        let mut rb = RunBuilder::from_style(&label, base_style).color("0563C1");
                        rb.east_asia_font = base_style.east_asia_font.clone();
                        let mut rpr = rb.build_rpr_xml();
                        rpr = rpr.replacen("</w:rPr>", r#"<w:u w:val="single"/></w:rPr>"#, 1);
                        let sp = space_preserve_attr(&label);
                        let esc_lbl = escape_xml_text(&label);
                        let run_xml = format!("<w:r>{rpr}<w:t{sp}>{esc_lbl}</w:t></w:r>");

                        flush_buf(&mut buf, &mut out, &mut track)?;
                        lc.next_rid += 1;
                        let rid = format!("rId{}", lc.next_rid);
                        lc.new_rels.push(format!(
                            r#"<Relationship Id="{}" Type="{HYPERLINK_REL_TYPE}" Target="{}" TargetMode="External"/>"#,
                            escape_xml_attr(&rid),
                            escape_xml_attr(url_trimmed),
                        ));
                        let wrapped = match track.as_deref_mut() {
                            Some(tb) => tb.wrap_insertion(&run_xml)?,
                            None => run_xml,
                        };
                        out.push_str(&format!(
                            r#"<w:hyperlink r:id="{}">{wrapped}</w:hyperlink>"#,
                            escape_xml_attr(&rid)
                        ));
                        continue;
                    }
                }

                let placeholder = match (alt_trimmed.is_empty(), url_trimmed.is_empty()) {
                    (false, false) => format!("[Image: {alt_trimmed} ({url_trimmed})]"),
                    (false, true) => format!("[Image: {alt_trimmed}]"),
                    (true, false) => format!("[Image: {url_trimmed}]"),
                    (true, true) => "[Image]".to_string(),
                };
                let run_xml = RunBuilder::from_style(&placeholder, base_style)
                    .italic(true)
                    .color("595959")
                    .build_xml();
                buf.push_str(&run_xml);
            }
        }
    }

    flush_buf(&mut buf, &mut out, &mut track)?;
    Ok(out)
}

fn parse_flex_para_selector(raw: &str) -> Result<ParaSelector, ReviewError> {
    let t = raw.trim();
    let is_para = t.starts_with("id:")
        || t.starts_with("bm:")
        || (t.starts_with('p') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()))
        || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()));
    if is_para {
        ParaSelector::from_args(Some(t), None)
    } else {
        ParaSelector::from_args(None, Some(t))
    }
}

fn resolve_heading_style_id(styles_xml: Option<&str>, level: u8) -> String {
    let default_id = format!("Heading{level}");
    if let Some(sxml) = styles_xml {
        if let Some(found) = resolve_style_id(sxml, &format!("Heading {level}")) {
            return found;
        }
        if let Some(found) = resolve_style_id(sxml, &default_id) {
            return found;
        }
    }
    default_id
}

fn ensure_doc_xmlns(doc_xml: &str, attr_name: &str, uri: &str) -> Result<String, ReviewError> {
    let Some((b_start, b_end)) = find_root_open_tag_span(doc_xml) else {
        return Ok(doc_xml.to_string());
    };
    let tag = &doc_xml[b_start..b_end];
    if tag.contains(&format!("{attr_name}=")) {
        return Ok(doc_xml.to_string());
    }
    let insert_at = if tag.ends_with("/>") {
        b_end - 2
    } else {
        b_end - 1
    };
    let ins = format!(r#" {attr_name}="{uri}""#);
    let mut out = String::with_capacity(doc_xml.len() + ins.len());
    out.push_str(&doc_xml[..insert_at]);
    out.push_str(&ins);
    out.push_str(&doc_xml[insert_at..]);
    verify_well_formed_xml(&out)?;
    Ok(out)
}

fn append_markdown_core(
    doc_xml: &str,
    styles_xml: Option<&str>,
    numbering_xml: Option<&str>,
    ct_xml: Option<&str>,
    rels_xml: Option<&str>,
    markdown: &str,
    opts: &AppendMarkdownOptions,
) -> Result<
    (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        AppendMarkdownReport,
    ),
    ReviewError,
> {
    let blocks = parse_md_blocks(markdown);
    if blocks.is_empty() {
        return Ok((
            doc_xml.to_string(),
            None,
            None,
            None,
            AppendMarkdownReport {
                paragraphs_inserted: 0,
                headings_inserted: 0,
                lists_inserted: 0,
                tables_inserted: 0,
                math_blocks_inserted: 0,
                track_changes: opts.track_changes,
                numbering_created: false,
            },
        ));
    }

    let idx = DocumentIndex::parse(doc_xml)?;
    let (insert_offset, base_run_style, base_ppr) = if let Some(ref sel_str) = opts.after {
        let sel = parse_flex_para_selector(sel_str)?;
        let p = resolve_paragraph(&idx, &sel)?;
        if p.in_textbox {
            return Err(ReviewError::Edit(format!(
                "cannot append markdown after textbox paragraph p{}",
                p.index
            )));
        }
        let tpl = extract_para_style_template(p.span.slice(doc_xml));
        (p.span.end, tpl.run_style, tpl.p_pr_xml)
    } else {
        let slots = find_body_section_slots(doc_xml)?;
        let pos = if let Some(trailing) = slots.last().filter(|s| s.is_body_trailing) {
            trailing.span.start
        } else {
            let (_, body_close) = find_body_bounds(doc_xml).ok_or_else(|| {
                ReviewError::Xml("missing <w:body>...</w:body> in word/document.xml".to_string())
            })?;
            body_close
        };
        let tpl = idx
            .paragraphs
            .last()
            .map(|p| extract_para_style_template(p.span.slice(doc_xml)))
            .unwrap_or_default();
        (pos, tpl.run_style, tpl.p_pr_xml)
    };

    let mut cur_ct = ct_xml.map(str::to_string);
    let mut cur_rels = rels_xml.map(str::to_string);
    let mut cur_num = numbering_xml.map(str::to_string);
    let mut numbering_created = false;

    let has_bullet = blocks
        .iter()
        .any(|b| matches!(b, MdBlock::ListItem { ordered: false, .. }));
    let has_ordered = blocks
        .iter()
        .any(|b| matches!(b, MdBlock::ListItem { ordered: true, .. }));

    let mut bullet_num_id = None;
    let mut ordered_num_id = None;
    if has_bullet || has_ordered {
        numbering_created = cur_num.is_none();
        if has_bullet {
            let (new_num_xml, _, nid) =
                upsert_numbering_definition(cur_num.as_deref(), ListKind::Bullet, None)?;
            cur_num = Some(new_num_xml);
            bullet_num_id = Some(nid);
        }
        if has_ordered {
            let (new_num_xml, _, nid) =
                upsert_numbering_definition(cur_num.as_deref(), ListKind::Decimal, None)?;
            cur_num = Some(new_num_xml);
            ordered_num_id = Some(nid);
        }
        if let Some(ct) = cur_ct.take() {
            let (updated_ct, _) = ensure_numbering_in_content_types(&ct)?;
            cur_ct = Some(updated_ct);
        }
        if let Some(rels) = cur_rels.take() {
            let (updated_rels, _) = ensure_numbering_in_rels(&rels)?;
            cur_rels = Some(updated_rels);
        }
    }

    let max_rid = if let Some(ref rels) = cur_rels {
        parse_rels(rels)?
            .iter()
            .filter_map(|r| {
                r.id.strip_prefix("rId")
                    .and_then(|s| s.parse::<usize>().ok())
            })
            .max()
            .unwrap_or(0)
    } else {
        0
    };
    let mut new_rels: Vec<String> = Vec::new();
    let mut link_collector = cur_rels.as_ref().map(|_| LinkCollector {
        next_rid: max_rid,
        new_rels: &mut new_rels,
    });

    let date_iso = opts
        .date_iso
        .clone()
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.author,
            &date_iso,
            idx.revision_stats.max_id,
        ))
    } else {
        None
    };

    let mut xml_out = String::new();
    let mut paragraphs_inserted = 0usize;
    let mut headings_inserted = 0usize;
    let mut lists_inserted = 0usize;
    let mut tables_inserted = 0usize;
    let mut math_blocks_inserted = 0usize;

    for blk in blocks {
        match blk {
            MdBlock::Heading { level, text } => {
                headings_inserted += 1;
                paragraphs_inserted += 1;
                let style_id = resolve_heading_style_id(styles_xml, level);
                let outline_val = level.saturating_sub(1);
                let mut ppr = format!(
                    r#"<w:pPr><w:pStyle w:val="{}"/><w:keepNext/><w:outlineLvl w:val="{outline_val}"/></w:pPr>"#,
                    escape_xml_attr(&style_id)
                );
                if let Some(ref mut t) = tb {
                    let pid = t.alloc_id();
                    ppr = inject_ppr_revision_marker(&ppr, "ins", pid, &opts.author, &date_iso);
                }
                let runs = compile_md_inline_to_ooxml(
                    &text,
                    &base_run_style,
                    tb.as_mut(),
                    link_collector.as_mut(),
                )?;
                xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
            }
            MdBlock::DisplayMath { latex } => {
                math_blocks_inserted += 1;
                paragraphs_inserted += 1;
                let omml = compile_latex_to_omml(&latex, true).map_err(|e| {
                    ReviewError::Edit(format!("invalid display math '{latex}': {e}"))
                })?;
                let issues = lint_omml(&omml);
                if !issues.is_empty() {
                    return Err(ReviewError::Edit(format!(
                        "display math '{latex}' failed OMML lint: {}",
                        issues[0].message
                    )));
                }
                let ppr = if let Some(ref mut t) = tb {
                    let pid = t.alloc_id();
                    inject_ppr_revision_marker("<w:pPr/>", "ins", pid, &opts.author, &date_iso)
                } else {
                    String::new()
                };
                xml_out.push_str(&format!("<w:p>{ppr}{omml}</w:p>"));
            }
            MdBlock::CodeBlock { lines } => {
                let mut code_style = base_run_style.clone();
                code_style.font = "Courier New".to_string();
                code_style.east_asia_font = None;
                for line in lines {
                    paragraphs_inserted += 1;
                    let ppr = if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        inject_ppr_revision_marker("<w:pPr/>", "ins", pid, &opts.author, &date_iso)
                    } else {
                        String::new()
                    };
                    let run_xml = RunBuilder::from_style(&line, &code_style).build_xml();
                    let runs = match tb.as_mut() {
                        Some(t) => t.wrap_insertion(&run_xml)?,
                        None => run_xml,
                    };
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
            }
            MdBlock::ListItem {
                ordered,
                level,
                text,
            } => {
                lists_inserted += 1;
                paragraphs_inserted += 1;
                let nid = if ordered {
                    ordered_num_id.unwrap_or(1)
                } else {
                    bullet_num_id.unwrap_or(1)
                };
                let mut ppr = format!(
                    r#"<w:pPr><w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="{nid}"/></w:numPr></w:pPr>"#
                );
                if let Some(ref mut t) = tb {
                    let pid = t.alloc_id();
                    ppr = inject_ppr_revision_marker(&ppr, "ins", pid, &opts.author, &date_iso);
                }
                let runs = compile_md_inline_to_ooxml(
                    &text,
                    &base_run_style,
                    tb.as_mut(),
                    link_collector.as_mut(),
                )?;
                xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
            }
            MdBlock::Table { rows } => {
                tables_inserted += 1;
                let col_count = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
                let col_w = (9000usize / col_count).max(1200);
                let grid_cols: String = (0..col_count)
                    .map(|_| format!(r#"<w:gridCol w:w="{col_w}"/>"#))
                    .collect();
                let mut rows_xml = String::new();
                for (r_idx, r) in rows.iter().enumerate() {
                    let tr_pr = if r_idx == 0 {
                        "<w:trPr><w:tblHeader/><w:cantSplit/></w:trPr>"
                    } else {
                        "<w:trPr><w:cantSplit/></w:trPr>"
                    };
                    let mut cells_xml = String::new();
                    for c_idx in 0..col_count {
                        let cell_txt = r.get(c_idx).map(String::as_str).unwrap_or("");
                        let runs = compile_md_inline_to_ooxml(
                            cell_txt,
                            &base_run_style,
                            tb.as_mut(),
                            link_collector.as_mut(),
                        )?;
                        let ppr = if let Some(ref mut t) = tb {
                            let pid = t.alloc_id();
                            inject_ppr_revision_marker(
                                "<w:pPr/>",
                                "ins",
                                pid,
                                &opts.author,
                                &date_iso,
                            )
                        } else {
                            String::new()
                        };
                        cells_xml.push_str(&format!(
                            r#"<w:tc><w:tcPr><w:tcW w:w="{col_w}" w:type="dxa"/></w:tcPr><w:p>{ppr}{runs}</w:p></w:tc>"#
                        ));
                    }
                    rows_xml.push_str(&format!("<w:tr>{tr_pr}{cells_xml}</w:tr>"));
                }
                xml_out.push_str(&format!(
                    r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/><w:tblBorders><w:top w:val="single" w:sz="6" w:space="0" w:color="auto"/><w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/><w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideH w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideV w:val="single" w:sz="4" w:space="0" w:color="auto"/></w:tblBorders></w:tblPr><w:tblGrid>{grid_cols}</w:tblGrid>{rows_xml}</w:tbl>"#
                ));
            }
            MdBlock::Blockquote { depth, text } => {
                paragraphs_inserted += 1;
                let indent_twips = 720usize * (depth.max(1) as usize);
                let quote_style = styles_xml
                    .and_then(|s| resolve_style_id(s, "Quote"))
                    .map(|sid| format!(r#"<w:pStyle w:val="{}"/>"#, escape_xml_attr(&sid)))
                    .unwrap_or_default();
                let mut ppr = format!(
                    r#"<w:pPr>{quote_style}<w:pBdr><w:left w:val="single" w:sz="18" w:space="12" w:color="888888"/></w:pBdr><w:ind w:left="{indent_twips}"/></w:pPr>"#
                );
                if let Some(ref mut t) = tb {
                    let pid = t.alloc_id();
                    ppr = inject_ppr_revision_marker(&ppr, "ins", pid, &opts.author, &date_iso);
                }
                let runs = compile_md_inline_to_ooxml(
                    &text,
                    &base_run_style,
                    tb.as_mut(),
                    link_collector.as_mut(),
                )?;
                xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
            }
            MdBlock::HorizontalRule => {
                paragraphs_inserted += 1;
                let mut ppr = r#"<w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="auto"/></w:pBdr></w:pPr>"#.to_string();
                if let Some(ref mut t) = tb {
                    let pid = t.alloc_id();
                    ppr = inject_ppr_revision_marker(&ppr, "ins", pid, &opts.author, &date_iso);
                }
                xml_out.push_str(&format!("<w:p>{ppr}</w:p>"));
            }
            MdBlock::Paragraph { text } => {
                paragraphs_inserted += 1;
                let ppr = if let Some(ref mut t) = tb {
                    let pid = t.alloc_id();
                    let base = if base_ppr.is_empty() {
                        "<w:pPr/>"
                    } else {
                        &base_ppr
                    };
                    inject_ppr_revision_marker(base, "ins", pid, &opts.author, &date_iso)
                } else {
                    base_ppr.clone()
                };
                let runs = compile_md_inline_to_ooxml(
                    &text,
                    &base_run_style,
                    tb.as_mut(),
                    link_collector.as_mut(),
                )?;
                xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
            }
        }
    }

    if !new_rels.is_empty() {
        if let Some(rels) = cur_rels.take() {
            let close_idx = rels
                .rfind("</Relationships>")
                .ok_or_else(|| ReviewError::Xml("missing </Relationships>".to_string()))?;
            let mut p = PatchSet::new();
            p.insert_at(close_idx, new_rels.concat());
            cur_rels = Some(p.apply(&rels)?);
        }
    }

    let mut target_doc = doc_xml.to_string();
    let mut adj_offset = insert_offset;
    if xml_out.contains("<m:") {
        let before = target_doc.len();
        target_doc = ensure_doc_xmlns(
            &target_doc,
            "xmlns:m",
            "http://schemas.openxmlformats.org/officeDocument/2006/math",
        )?;
        adj_offset += target_doc.len().saturating_sub(before);
    }
    if xml_out.contains("r:id=") {
        let before = target_doc.len();
        target_doc = ensure_doc_xmlns(
            &target_doc,
            "xmlns:r",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
        )?;
        adj_offset += target_doc.len().saturating_sub(before);
    }

    let mut patches = PatchSet::new();
    patches.insert_at(adj_offset, xml_out);
    let updated_doc = patches.apply(&target_doc)?;
    verify_well_formed_xml(&updated_doc)?;

    Ok((
        updated_doc,
        cur_num,
        cur_ct,
        cur_rels,
        AppendMarkdownReport {
            paragraphs_inserted,
            headings_inserted,
            lists_inserted,
            tables_inserted,
            math_blocks_inserted,
            track_changes: opts.track_changes,
            numbering_created,
        },
    ))
}

/// Parses `markdown` into ECMA-376 OOXML paragraphs, headings, lists, pipe tables, and OMML math
/// and splices them into `doc_xml` via `PatchSet` (single-XML helper; list numbering definitions are
/// attached when calling [`append_markdown_to_pkg`]).
pub fn append_markdown_to_doc(
    doc_xml: &str,
    markdown: &str,
    opts: &AppendMarkdownOptions,
) -> Result<(String, AppendMarkdownReport), ReviewError> {
    let (updated_doc, _, _, _, rep) =
        append_markdown_core(doc_xml, None, None, None, None, markdown, opts)?;
    Ok((updated_doc, rep))
}

/// Parses `markdown` into ECMA-376 OOXML blocks and updates `word/document.xml` (plus
/// `word/numbering.xml`, `[Content_Types].xml`, and `word/_rels/document.xml.rels` when lists or
/// external hyperlinks are present) in `pkg` via `PatchSet`.
pub fn append_markdown_to_pkg<B: MergePackageWrite>(
    pkg: &mut B,
    markdown: &str,
    opts: &AppendMarkdownOptions,
) -> Result<AppendMarkdownReport, ReviewError> {
    let doc_xml = pkg.read_part_string("word/document.xml")?;
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(pkg.read_part_string("word/styles.xml")?)
    } else {
        None
    };
    let numbering_xml = if pkg.has_part("word/numbering.xml") {
        Some(pkg.read_part_string("word/numbering.xml")?)
    } else {
        None
    };
    let ct_xml = if pkg.has_part("[Content_Types].xml") {
        Some(pkg.read_part_string("[Content_Types].xml")?)
    } else {
        None
    };
    let rels_xml = if pkg.has_part("word/_rels/document.xml.rels") {
        Some(pkg.read_part_string("word/_rels/document.xml.rels")?)
    } else {
        None
    };

    let (updated_doc, updated_num, updated_ct, updated_rels, rep) = append_markdown_core(
        &doc_xml,
        styles_xml.as_deref(),
        numbering_xml.as_deref(),
        ct_xml.as_deref(),
        rels_xml.as_deref(),
        markdown,
        opts,
    )?;

    pkg.set_part_string("word/document.xml", &updated_doc);
    if let Some(nxml) = updated_num {
        pkg.set_part_string("word/numbering.xml", &nxml);
    }
    if let Some(ct) = updated_ct {
        pkg.set_part_string("[Content_Types].xml", &ct);
    }
    if let Some(rels) = updated_rels {
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemPkg(BTreeMap<String, Vec<u8>>);

    impl MemPkg {
        fn new() -> Self {
            Self(BTreeMap::new())
        }
        fn with_str(mut self, name: &str, body: &str) -> Self {
            self.0.insert(name.to_string(), body.as_bytes().to_vec());
            self
        }
        fn with_bytes(mut self, name: &str, data: Vec<u8>) -> Self {
            self.0.insert(name.to_string(), data);
            self
        }
    }

    impl MergePackageRead for MemPkg {
        fn has_part(&self, name: &str) -> bool {
            self.0.contains_key(name)
        }
        fn part_names(&self) -> Vec<String> {
            self.0.keys().cloned().collect()
        }
        fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
            let b = self
                .0
                .get(name)
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))?;
            String::from_utf8(b.clone()).map_err(|e| ReviewError::Edit(e.to_string()))
        }
        fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
            self.0
                .get(name)
                .cloned()
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))
        }
    }

    impl MergePackageWrite for MemPkg {
        fn set_part_string(&mut self, name: &str, content: &str) {
            self.0.insert(name.to_string(), content.as_bytes().to_vec());
        }
        fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
            self.0.insert(name.to_string(), data);
        }
    }

    #[test]
    fn exports_gfm_markdown_and_roundtrips_append_markdown() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p><w:p><w:r><w:t>Body text.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;
        let styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style><w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style></w:styles>"#;
        let core = r#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Climate Note</dc:title><dc:creator>Research Team</dc:creator></cp:coreProperties>"#;

        let mut pkg = MemPkg::new()
            .with_str("[Content_Types].xml", ct)
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels)
            .with_str("word/styles.xml", styles)
            .with_str("docProps/core.xml", core)
            .with_bytes("word/media/fig1.png", vec![1, 2, 3]);

        let md_snippet = concat!(
            "## Methods\n\n",
            "We compute **energy** and *mass* with `code` plus $x^2 + y_i$ and [docs](https://example.org).\n\n",
            "- First item\n",
            "  - Nested bullet\n",
            "1. Ordered one\n\n",
            "| Metric | Value |\n",
            "| --- | --- |\n",
            "| Alpha | 1.5 |\n\n",
            "$$\\frac{a}{b}$$\n",
        );

        let app_rep = append_markdown_to_pkg(
            &mut pkg,
            md_snippet,
            &AppendMarkdownOptions {
                after: Some("p1".to_string()),
                track_changes: true,
                author: "Reviewer".to_string(),
                date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            },
        )
        .unwrap();
        assert_eq!(app_rep.headings_inserted, 1);
        assert_eq!(app_rep.lists_inserted, 3);
        assert_eq!(app_rep.tables_inserted, 1);
        assert_eq!(app_rep.math_blocks_inserted, 1);
        assert!(app_rep.numbering_created);

        let exported_final = export_markdown(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Final,
                frontmatter: true,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        assert!(exported_final.markdown.contains("title: \"Climate Note\""));
        assert!(exported_final.markdown.contains("# Introduction"));
        assert!(exported_final.markdown.contains("## Methods"));
        assert!(exported_final.markdown.contains("**energy**"));
        assert!(exported_final.markdown.contains("*mass*"));
        assert!(exported_final.markdown.contains("`code`"));
        assert!(
            exported_final
                .markdown
                .contains("[docs](https://example.org)")
        );
        assert!(exported_final.markdown.contains("- First item"));
        assert!(exported_final.markdown.contains("  - Nested bullet"));
        assert!(exported_final.markdown.contains("1. Ordered one"));
        assert!(exported_final.markdown.contains("| Metric | Value |"));
        assert!(exported_final.markdown.contains("| Alpha | 1.5 |"));
        assert!(exported_final.markdown.contains("$$"));

        let exported_markup = export_markdown(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Markup,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        assert!(exported_markup.markdown.contains("++"));

        let exported_orig = export_markdown(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Original,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        assert!(!exported_orig.markdown.contains("Methods"));
    }

    #[test]
    fn exports_media_footnotes_and_revisions_cleanly() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Hello </w:t></w:r><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>old</w:delText></w:r></w:del><w:ins w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>new</w:t></w:r></w:ins><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Plot" descr="Trend plot"/><a:graphic><a:graphicData><a:blip r:embed="rId5"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/chart1.png"/></Relationships>"#;
        let fn_xml = r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote><w:footnote w:id="1"><w:p><w:r><w:t>Note text.</w:t></w:r></w:p></w:footnote></w:footnotes>"#;

        let pkg = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels)
            .with_str("word/footnotes.xml", fn_xml)
            .with_bytes("word/media/chart1.png", vec![0x89, b'P', b'N', b'G']);

        let res = export_markdown(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Markup,
                frontmatter: false,
                extract_media_prefix: Some("assets".to_string()),
            },
        )
        .unwrap();
        assert!(res.markdown.contains("~~old~~"));
        assert!(res.markdown.contains("++new++"));
        assert!(res.markdown.contains("[^1]"));
        assert!(res.markdown.contains("[^1]: Note text."));
        assert!(res.markdown.contains("![Trend plot](assets/chart1.png)"));
        assert_eq!(res.footnotes_exported, 1);
        assert_eq!(res.media_extracted.len(), 1);
        assert_eq!(res.media_extracted[0].part_path, "word/media/chart1.png");
    }

    #[test]
    fn export_markdown_with_media_sink_streams_without_buffering() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig1" descr="First figure"/><a:graphic><a:graphicData><a:blip r:embed="rId5"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="2" name="Fig2" descr="Second figure"/><a:graphic><a:graphicData><a:blip r:embed="rId6"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="3" name="Fig1Again" descr="Duplicate figure"/><a:graphic><a:graphicData><a:blip r:embed="rId5"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/chart1.png"/>"#,
            r#"<Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/diagram2.jpg"/>"#,
            r#"</Relationships>"#,
        );

        let chart_bytes = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
        let diagram_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 5, 6];
        let pkg = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels)
            .with_bytes("word/media/chart1.png", chart_bytes.clone())
            .with_bytes("word/media/diagram2.jpg", diagram_bytes.clone())
            .with_bytes("word/media/unused.png", vec![9, 9, 9]);

        let opts = ExportMarkdownOptions {
            view: MarkdownView::Final,
            frontmatter: false,
            extract_media_prefix: Some("assets/".to_string()),
        };

        let buffered = export_markdown(&pkg, &opts).unwrap();
        let mut streamed: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut sink_calls = 0usize;
        let streamed_res = export_markdown_with_media_sink(&pkg, &opts, &mut |rel_path, bytes| {
            sink_calls += 1;
            streamed.insert(rel_path.to_string(), bytes.to_vec());
            Ok(())
        })
        .unwrap();

        assert!(streamed_res.media_extracted.is_empty());
        assert_eq!(streamed_res.markdown, buffered.markdown);
        assert_eq!(
            streamed_res.paragraphs_exported,
            buffered.paragraphs_exported
        );
        assert_eq!(sink_calls, 2);
        assert_eq!(buffered.media_extracted.len(), 2);
        for item in &buffered.media_extracted {
            assert_eq!(streamed.get(&item.rel_path), Some(&item.bytes));
        }
        assert!(!streamed.contains_key("assets/unused.png"));

        let err = export_markdown_with_media_sink(&pkg, &opts, &mut |_rel_path, _bytes| {
            Err(ReviewError::Edit("sink failure".to_string()))
        })
        .unwrap_err();
        assert!(err.to_string().contains("sink failure"));
    }

    #[test]
    fn append_markdown_supports_bom_strike_vs_sub_images_blockquotes_and_hr() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Start.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;
        let styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style><w:style w:type="paragraph" w:styleId="Quote"><w:name w:val="Quote"/></w:style></w:styles>"#;

        let mut pkg = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels)
            .with_str("word/styles.xml", styles);

        let md = concat!(
            "\u{FEFF}# BOM Title\n\n",
            "Replace ~~old phrase~~ with H~2~O and keep literal ~~unclosed.\n\n",
            "> First quote line\n",
            "> second quote line with ~~strike~~\n",
            ">\n",
            "> > Nested quote\n\n",
            "---\n\n",
            "Local ![Plot](assets/chart1.png) and remote ![Remote](https://example.org/fig.png).\n",
        );

        let rep = append_markdown_to_pkg(
            &mut pkg,
            md,
            &AppendMarkdownOptions {
                after: None,
                track_changes: false,
                author: "Tester".to_string(),
                date_iso: None,
            },
        )
        .unwrap();

        assert_eq!(rep.headings_inserted, 1);
        // 1 heading + 1 strike/sub para + 2 blockquote paras + 1 HR para + 1 image para = 6
        assert_eq!(rep.paragraphs_inserted, 6);

        let updated_doc = pkg.read_part_string("word/document.xml").unwrap();
        let updated_rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        verify_well_formed_xml(&updated_doc).unwrap();
        verify_well_formed_xml(&updated_rels).unwrap();

        // BOM stripped cleanly so # BOM Title parsed as Heading1
        assert!(!updated_doc.contains('\u{FEFF}'));
        assert!(updated_doc.contains(r#"<w:pStyle w:val="Heading1"/>"#));

        // ~~old phrase~~ emitted <w:strike/>, H~2~O emitted subscript, and ~~unclosed stayed plain
        assert!(updated_doc.contains(r#"<w:strike/>"#));
        assert!(updated_doc.contains(r#"<w:vertAlign w:val="subscript"/>"#));
        assert!(updated_doc.contains("old phrase"));
        assert!(updated_doc.contains("~~unclosed."));
        assert!(!updated_doc.contains(r#"<w:vertAlign w:val="subscript"/></w:rPr><w:t></w:t>"#));

        // Blockquotes rendered with Quote style, left border, and depth-scaled indent
        assert!(updated_doc.contains(r#"<w:pStyle w:val="Quote"/>"#));
        assert!(updated_doc.contains(r#"<w:pBdr><w:left w:val="single""#));
        assert!(updated_doc.contains(r#"<w:ind w:left="720"/>"#));
        assert!(updated_doc.contains(r#"<w:ind w:left="1440"/>"#));
        assert!(updated_doc.contains("First quote line second quote line with "));

        // Horizontal rule rendered with bottom border
        assert!(updated_doc.contains(r#"<w:pBdr><w:bottom w:val="single""#));

        // Images: no stray `!`, local path becomes inert placeholder (no disk I/O / no external rel),
        // remote http(s) becomes external hyperlink
        assert!(!updated_doc.contains("!["));
        assert!(!updated_doc.contains("!<w:"));
        assert!(updated_doc.contains("[Image: Plot (assets/chart1.png)]"));
        assert!(!updated_rels.contains("assets/chart1.png"));
        assert!(updated_doc.contains("[Image: Remote]"));
        assert!(updated_rels.contains(r#"Target="https://example.org/fig.png""#));

        // Round-trip export preserves ~~old phrase~~ and ~2~
        let exported = export_markdown(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Final,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        assert!(exported.markdown.contains("# BOM Title"));
        assert!(exported.markdown.contains("~~old phrase~~"));
        assert!(exported.markdown.contains("H~2~O"));
    }

    #[test]
    fn parse_md_blocks_and_inline_edge_cases_without_disk_io() {
        let blocks = parse_md_blocks("\u{FEFF}- - -\n***\n___\n> Quoted\nPlain");
        assert!(matches!(blocks[0], MdBlock::HorizontalRule));
        assert!(matches!(blocks[1], MdBlock::HorizontalRule));
        assert!(matches!(blocks[2], MdBlock::HorizontalRule));
        assert!(matches!(
            &blocks[3],
            MdBlock::Blockquote { depth: 1, text } if text == "Quoted"
        ));
        assert!(matches!(
            &blocks[4],
            MdBlock::Paragraph { text } if text == "Plain"
        ));

        let inlines = parse_md_inline("![alt](nonexistent/local/file.png) ~~del~~ H~2~O");
        assert!(matches!(
            &inlines[0],
            MdInline::Image { alt, url } if alt == "alt" && url == "nonexistent/local/file.png"
        ));
        assert!(matches!(
            &inlines[2],
            MdInline::Text { text, strike: true, sub: false, .. } if text == "del"
        ));
        assert!(matches!(
            &inlines[4],
            MdInline::Text { text, strike: false, sub: true, .. } if text == "2"
        ));

        // append_markdown_to_doc must also render ![alt](...) safely with zero disk I/O
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Base</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let (out_doc, _) = append_markdown_to_doc(
            doc,
            "![Missing](nonexistent/secret.png)",
            &AppendMarkdownOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&out_doc).unwrap();
        assert!(out_doc.contains("[Image: Missing (nonexistent/secret.png)]"));
        assert!(!out_doc.contains('!'));
    }
}
