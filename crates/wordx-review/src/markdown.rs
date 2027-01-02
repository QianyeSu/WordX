use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_omml::{compile_latex_to_omml, extract_readable_math};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_attr, escape_xml_text,
    extract_para_style_template, inject_ppr_revision_marker, parse_table_structure,
    space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::comments::{CommentItem, parse_comments_full};
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::figure::{
    FigureHAlign, FigureWrapMode, IMAGE_REL_TYPE, ImageFormat, ImageInfo, build_drawing_xml,
    build_svg_drawing_xml_with_wrap, collect_drawing_names, compute_target_emu_with_max_width,
    ensure_image_content_type, ensure_svg_content_type, next_doc_pr_id_across_parts,
    next_media_paths, read_image_info, section_textwidth_emu,
};
use crate::footnotes::{NoteKind, ensure_notes_in_content_types, ensure_notes_in_rels, list_notes};
use crate::layout::{find_body_bounds, find_body_section_slots};
use crate::merge::{MergePackageRead, MergePackageWrite, find_root_open_tag_span, parse_rels};
use crate::numbering::{
    ListKind, NumberingLookup, ensure_numbering_in_content_types, ensure_numbering_in_rels,
    parse_numbering_lookup, upsert_numbering_definition,
};
use crate::rich::{find_closing_double, find_closing_unescaped};
use crate::sanitize::{inspect_metadata, resolve_rel_target};
use crate::stats::infer_heading_level_from_name;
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

/// Extended options controlling `.docx` -> Markdown export.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExportMarkdownExtOptions {
    pub base: ExportMarkdownOptions,
    pub include_comments: bool,
    /// Optional inclusive 0-based paragraph index range `(start_p_idx, end_p_idx)`
    /// scoping exported body paragraphs and tables (e.g. for `--section`).
    pub para_range: Option<(usize, usize)>,
}

/// Result returned by [`export_markdown_with_ext_opts`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportMarkdownResult {
    pub markdown: String,
    pub paragraphs_exported: usize,
    pub tables_exported: usize,
    pub headings_exported: usize,
    pub lists_exported: usize,
    pub math_exported: usize,
    pub footnotes_exported: usize,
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

/// Structured YAML frontmatter parsed from a leading `--- ... ---` block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedFrontmatter {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub extra: BTreeMap<String, String>,
}

/// Extended options controlling Markdown -> OOXML conversion and package insertion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendMarkdownExtOptions {
    pub base: AppendMarkdownOptions,
    /// Replace/omit a trailing empty scaffold `<w:p/>` right before `<w:sectPr>` when
    /// `base.after` is `None` (used by `--from-md` so blank scaffolds have no stray empty paragraph).
    pub no_trailing_empty_para: bool,
    /// Propagate parsed YAML frontmatter (`title`, `author`, `subject`, `description`, `keywords`)
    /// into `docProps/core.xml`.
    pub apply_frontmatter_to_core: bool,
}

impl Default for AppendMarkdownExtOptions {
    fn default() -> Self {
        Self {
            base: AppendMarkdownOptions::default(),
            no_trailing_empty_para: false,
            apply_frontmatter_to_core: true,
        }
    }
}

/// Default maximum byte size allowed for a single embedded Markdown image (16 MiB).
pub const DEFAULT_MAX_MD_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum cumulative media bytes embedded during a single Markdown import (64 MiB).
pub const DEFAULT_MAX_MD_TOTAL_MEDIA_BYTES: usize = 64 * 1024 * 1024;

/// Per-image and per-import byte limits for caller-injected Markdown image embedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImageLimits {
    pub max_image_bytes: usize,
    pub max_total_media_bytes: usize,
}

impl Default for MarkdownImageLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: DEFAULT_MAX_MD_IMAGE_BYTES,
            max_total_media_bytes: DEFAULT_MAX_MD_TOTAL_MEDIA_BYTES,
        }
    }
}

/// Validated local image payload returned by a caller-injected Markdown image resolver.
#[derive(Debug, Clone)]
pub struct ResolvedMarkdownImage {
    pub bytes: Vec<u8>,
    /// Optional display name (for example the file stem); falls back to alt text or URL stem.
    pub name: Option<String>,
}

/// Outcome of attempting to resolve a local Markdown image URL via a caller-injected resolver.
#[derive(Debug, Clone)]
pub enum MarkdownImageResolution {
    /// Local image bytes resolved and ready for format inspection and DrawingML embedding.
    Resolved(ResolvedMarkdownImage),
    /// Image could not be resolved or was blocked (missing file, sandbox denial, size limit, etc.);
    /// falls back to the italic placeholder text and records `reason` in `image_warnings`.
    Skipped { reason: String },
}

/// Extended summary returned by [`append_markdown_to_pkg_ext`] and
/// [`append_markdown_to_pkg_ext_with_image_resolver`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendMarkdownExtReport {
    pub base: AppendMarkdownReport,
    pub footnotes_inserted: usize,
    pub callouts_inserted: usize,
    pub task_items_inserted: usize,
    #[serde(default)]
    pub images_embedded: usize,
    #[serde(default)]
    pub images_skipped: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_warnings: Vec<String>,
    pub frontmatter: Option<ParsedFrontmatter>,
}

/// Base summary included in [`AppendMarkdownExtReport`] returned by [`append_markdown_to_pkg_ext`].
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
    TaskItem {
        level: u8,
        checked: bool,
        text: String,
    },
    Blockquote {
        depth: u8,
        text: String,
    },
    CodeBlock {
        lang: Option<String>,
        line: String,
    },
    DisplayMath(String),
    Paragraph(String),
    Table(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StyleBlockRole {
    Quote,
    Code,
    CodeChar,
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
            | "dejavu sans mono"
            | "liberation mono"
            | "source code pro"
            | "sf mono"
            | "cascadia code"
            | "cascadia mono"
            | "inconsolata"
            | "ubuntu mono"
    )
}

fn classify_style_role(style_type: &str, name_or_id: &str) -> Option<StyleBlockRole> {
    let lower = name_or_id.trim().to_ascii_lowercase();
    if style_type.eq_ignore_ascii_case("character") {
        if matches!(
            lower.as_str(),
            "code" | "code char" | "codechar" | "inline code" | "inlinecode"
        ) {
            return Some(StyleBlockRole::CodeChar);
        }
        return None;
    }
    if matches!(
        lower.as_str(),
        "quote"
            | "intense quote"
            | "intensequote"
            | "block text"
            | "blocktext"
            | "blockquote"
            | "block quote"
            | "quotations"
            | "引文"
            | "引用"
    ) {
        return Some(StyleBlockRole::Quote);
    }
    if matches!(
        lower.as_str(),
        "code"
            | "code block"
            | "codeblock"
            | "source code"
            | "sourcecode"
            | "preformatted"
            | "html preformatted"
            | "htmlpreformatted"
            | "macro text"
            | "macrotext"
            | "verbatim"
            | "listing"
            | "代码块"
            | "代码"
    ) || lower.starts_with("code-")
        || lower.starts_with("code_")
        || lower.starts_with("language-")
    {
        return Some(StyleBlockRole::Code);
    }
    if matches!(
        lower.as_str(),
        "code char" | "codechar" | "inline code" | "inlinecode"
    ) {
        return Some(StyleBlockRole::CodeChar);
    }
    None
}

fn parse_styles_info(
    styles_xml: &str,
) -> (HashMap<String, Option<u8>>, HashMap<String, StyleBlockRole>) {
    let mut headings = HashMap::new();
    let mut roles = HashMap::new();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut cur_id: Option<String> = None;
    let mut cur_type = String::new();
    let mut cur_name: Option<String> = None;
    let mut cur_outline: Option<Option<u8>> = None;
    let mut ppr_change_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:style" => {
                    cur_id = wordx_span::attr_value_strict(e, "w:styleId");
                    cur_type = wordx_span::attr_value_strict(e, "w:type").unwrap_or_default();
                    cur_name = None;
                    cur_outline = None;
                    ppr_change_depth = 0;
                }
                "w:pPrChange" if cur_id.is_some() => {
                    ppr_change_depth += 1;
                }
                "w:name" if cur_id.is_some() && ppr_change_depth == 0 => {
                    cur_name = wordx_span::attr_value_strict(e, "w:val");
                }
                "w:outlineLvl" if cur_id.is_some() && ppr_change_depth == 0 => {
                    if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                        .and_then(|v| v.trim().parse::<u8>().ok())
                    {
                        cur_outline = Some((v <= 8).then_some(v + 1));
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                "w:name" if cur_id.is_some() && ppr_change_depth == 0 => {
                    cur_name = wordx_span::attr_value_strict(e, "w:val");
                }
                "w:outlineLvl" if cur_id.is_some() && ppr_change_depth == 0 => {
                    if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                        .and_then(|v| v.trim().parse::<u8>().ok())
                    {
                        cur_outline = Some((v <= 8).then_some(v + 1));
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "w:pPrChange" if ppr_change_depth > 0 => {
                    ppr_change_depth -= 1;
                }
                "w:style" => {
                    if let Some(sid) = cur_id.take() {
                        match cur_outline {
                            Some(explicit) => {
                                headings.insert(sid.clone(), explicit);
                            }
                            None => {
                                if let Some(l) = cur_name
                                    .as_deref()
                                    .and_then(infer_heading_level_from_name)
                                    .or_else(|| infer_heading_level_from_name(&sid))
                                {
                                    headings.insert(sid.clone(), Some(l));
                                }
                            }
                        }
                        let role = cur_name
                            .as_deref()
                            .and_then(|n| classify_style_role(&cur_type, n))
                            .or_else(|| classify_style_role(&cur_type, &sid));
                        if let Some(r) = role {
                            roles.insert(sid, r);
                        }
                    }
                    cur_type.clear();
                    cur_name = None;
                    cur_outline = None;
                    ppr_change_depth = 0;
                }
                _ => {}
            },
            _ => {}
        }
    }

    (headings, roles)
}

fn infer_code_lang(style_id: Option<&str>) -> Option<String> {
    let sid = style_id?.trim();
    let lower = sid.to_ascii_lowercase();
    for prefix in ["code-", "code_", "language-"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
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
    style_headings: &'a HashMap<String, Option<u8>>,
    style_roles: &'a HashMap<String, StyleBlockRole>,
    numbering_lookup: &'a NumberingLookup,
    rels_map: &'a HashMap<String, RelMeta>,
    comments_map: &'a HashMap<String, CommentItem>,
    include_comments: bool,
    referenced_comments: BTreeSet<String>,
    media_seen: BTreeSet<String>,
    media_sink: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), ReviewError>,
    referenced_footnotes: BTreeSet<u64>,
    referenced_endnotes: BTreeSet<u64>,
    math_count: usize,
}

fn strip_callout_bold_prefix(text: &str) -> String {
    for tag in [
        "[!NOTE]",
        "[!TIP]",
        "[!IMPORTANT]",
        "[!WARNING]",
        "[!CAUTION]",
    ] {
        let bold_tag = format!("**{tag}**");
        if let Some(rest) = text.strip_prefix(&bold_tag) {
            return format!("{tag}{rest}");
        }
    }
    text.to_string()
}

fn parse_task_prefix(text: &str) -> Option<(bool, &str)> {
    if let Some(rest) = text.strip_prefix("☐ ") {
        return Some((false, rest));
    }
    if let Some(rest) = text.strip_prefix("□ ") {
        return Some((false, rest));
    }
    if let Some(rest) = text.strip_prefix("☑ ") {
        return Some((true, rest));
    }
    if text == "☐" || text == "□" {
        return Some((false, ""));
    }
    if text == "☑" {
        return Some((true, ""));
    }
    None
}

#[inline]
fn is_visible_in_view(view: MarkdownView, del_depth: usize, ins_depth: usize) -> bool {
    match view {
        MarkdownView::Final => del_depth == 0,
        MarkdownView::Original => ins_depth == 0,
        MarkdownView::Markup => true,
    }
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
                (self.media_sink)(&rel_path, &bytes)?;
                self.media_seen.insert(media_part);
            }
            Ok(format!("![{alt_clean}]({rel_path})"))
        } else {
            Ok(format!("![{alt_clean}]({})", rel.target))
        }
    }

    fn emit_comment_ref(
        &mut self,
        cid: &str,
        out: &mut String,
        hyperlink_buf: &mut String,
        in_hyperlink: bool,
    ) -> bool {
        if !self.include_comments {
            return false;
        }
        let Some(c) = self.comments_map.get(cid) else {
            return false;
        };
        self.referenced_comments.insert(cid.to_string());
        let clean_text = c.text.replace('\r', "").replace('\n', " ");
        let marker = format!("[comment #{} by {}: {}]", c.id, c.author, clean_text);
        if in_hyperlink {
            hyperlink_buf.push_str(&marker);
        } else {
            out.push_str(&marker);
        }
        true
    }

    fn emit_note_ref(
        &mut self,
        e: &quick_xml::events::BytesStart<'_>,
        is_endnote: bool,
        out: &mut String,
        hyperlink_buf: &mut String,
        in_hyperlink: bool,
    ) -> bool {
        let Some(id) = wordx_span::attr_value_strict(e, "w:id").and_then(|s| s.parse::<u64>().ok())
        else {
            return false;
        };
        if id == 0 {
            return false;
        }
        let marker = if is_endnote {
            self.referenced_endnotes.insert(id);
            format!("[^e{id}]")
        } else {
            self.referenced_footnotes.insert(id);
            format!("[^{id}]")
        };
        if in_hyperlink {
            hyperlink_buf.push_str(&marker);
        } else {
            out.push_str(&marker);
        }
        true
    }

    #[inline]
    fn apply_rpr_tag_props(
        &self,
        tag_name: &str,
        e: &quick_xml::events::BytesStart<'_>,
        del_depth: usize,
        cur_rpr: &mut RunProps,
    ) {
        match tag_name {
            "w:rStyle" => {
                if let Some(rs) = wordx_span::attr_value_strict(e, "w:val")
                    && (self.style_roles.get(&rs) == Some(&StyleBlockRole::CodeChar)
                        || self.style_roles.get(&rs) == Some(&StyleBlockRole::Code)
                        || classify_style_role("character", &rs) == Some(StyleBlockRole::CodeChar))
                {
                    cur_rpr.code = true;
                }
            }
            "w:b" => cur_rpr.bold = wordx_span::parse_on_off_strict(e),
            "w:i" => cur_rpr.italic = wordx_span::parse_on_off_strict(e),
            "w:strike" => {
                if del_depth == 0 || self.opts.view != MarkdownView::Markup {
                    cur_rpr.strike = wordx_span::parse_on_off_strict(e);
                }
            }
            "w:rFonts" => {
                if let Some(f) = wordx_span::attr_value_strict(e, "w:ascii")
                    .or_else(|| wordx_span::attr_value_strict(e, "w:hAnsi"))
                    && is_monospace_font(&f)
                {
                    cur_rpr.code = true;
                }
            }
            "w:vertAlign" => {
                if let Some(v) = wordx_span::attr_value_strict(e, "w:val") {
                    match v.as_str() {
                        "superscript" => cur_rpr.sup = true,
                        "subscript" => cur_rpr.sub = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn render_paragraph(&mut self, para_xml: &str) -> Result<Option<ExportBlock>, ReviewError> {
        let (blk, _) = self.render_paragraph_inner(para_xml, false)?;
        Ok(blk)
    }

    fn render_paragraph_inner(
        &mut self,
        para_xml: &str,
        in_table_cell: bool,
    ) -> Result<(Option<ExportBlock>, Option<String>), ReviewError> {
        let mut style_id: Option<String> = None;
        let mut inline_outline_lvl: Option<Option<u8>> = None;
        let mut num_id: Option<u64> = None;
        let mut ilvl: u8 = 0;
        let mut p_bdr_left = false;
        let mut in_pbdr = false;
        let mut ind_left_twips: Option<usize> = None;
        let mut jc_val: Option<String> = None;

        let mut reader = Reader::from_str(para_xml);
        reader.config_mut().trim_text(false);

        let mut ppr_depth = 0usize;
        let mut ppr_change_depth = 0usize;
        let mut in_num_pr = false;
        let mut fallback_depth = 0usize;
        let mut txbx_depth = 0usize;
        let mut ins_depth = 0usize;
        let mut del_depth = 0usize;

        let mut in_run = false;
        let mut rpr_depth = 0usize;
        let mut rpr_change_depth = 0usize;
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
        let mut math_visible = true;

        let mut in_hyperlink = false;
        let mut hyperlink_visible = true;
        let mut hyperlink_target: Option<String> = None;
        let mut hyperlink_buf = String::new();

        let mut drawing_depth = 0usize;
        let mut pending_alt = String::new();
        let mut pending_img_rid: Option<String> = None;

        let mut out = String::new();
        let mut raw_out = String::new();
        let mut only_display_math = true;
        let mut has_any_display_math = false;
        let mut last_display_latex = String::new();
        let mut saw_visible_text = false;
        let mut all_runs_monospace = true;
        let mut has_non_code_rich_elems = false;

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
                            math_visible = is_visible_in_view(self.opts.view, del_depth, ins_depth);
                            if math_visible {
                                has_non_code_rich_elems = true;
                            }
                        }
                        "m:oMath" => {
                            math_depth = 1;
                            math_start = ev_start;
                            math_is_display = false;
                            math_visible = is_visible_in_view(self.opts.view, del_depth, ins_depth);
                            if math_visible {
                                has_non_code_rich_elems = true;
                            }
                        }
                        "w:pPr" if !in_run => ppr_depth += 1,
                        "w:pPrChange" if ppr_depth > 0 => ppr_change_depth += 1,
                        "w:pStyle" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            style_id = wordx_span::attr_value_strict(e, "w:val");
                        }
                        "w:outlineLvl" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|v| v.trim().parse::<u8>().ok())
                            {
                                inline_outline_lvl = Some((v <= 8).then_some(v + 1));
                            }
                        }
                        "w:pBdr" if ppr_depth == 1 && ppr_change_depth == 0 => in_pbdr = true,
                        "w:left" if in_pbdr && ppr_change_depth == 0 => {
                            if wordx_span::attr_value_strict(e, "w:val").is_none_or(|v| {
                                !v.eq_ignore_ascii_case("none") && !v.eq_ignore_ascii_case("nil")
                            }) {
                                p_bdr_left = true;
                            }
                        }
                        "w:ind" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            ind_left_twips = wordx_span::attr_value_strict(e, "w:left")
                                .and_then(|s| s.parse().ok());
                        }
                        "w:jc" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            jc_val = wordx_span::attr_value_strict(e, "w:val");
                        }
                        "w:numPr" if ppr_depth == 1 && ppr_change_depth == 0 => in_num_pr = true,
                        "w:numId" if in_num_pr && ppr_change_depth == 0 => {
                            num_id = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|s| s.parse().ok());
                        }
                        "w:ilvl" if in_num_pr && ppr_change_depth == 0 => {
                            ilvl = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                        }
                        "w:ins" | "w:moveTo" if ppr_depth == 0 => {
                            ins_depth += 1;
                            if self.opts.view == MarkdownView::Markup && ins_depth == 1 {
                                if in_hyperlink {
                                    hyperlink_buf.push_str("++");
                                } else {
                                    out.push_str("++");
                                }
                            }
                        }
                        "w:del" | "w:moveFrom" if ppr_depth == 0 => {
                            del_depth += 1;
                            if self.opts.view == MarkdownView::Markup && del_depth == 1 {
                                if in_hyperlink {
                                    hyperlink_buf.push_str("~~");
                                } else {
                                    out.push_str("~~");
                                }
                            }
                        }
                        "w:hyperlink" if ppr_depth == 0 => {
                            in_hyperlink = true;
                            hyperlink_visible =
                                is_visible_in_view(self.opts.view, del_depth, ins_depth);
                            if hyperlink_visible {
                                has_non_code_rich_elems = true;
                            }
                            hyperlink_buf.clear();
                            let rid = wordx_span::attr_value_strict(e, "r:id");
                            let anchor = wordx_span::attr_value_strict(e, "w:anchor");
                            hyperlink_target = rid
                                .and_then(|id| self.rels_map.get(&id).map(|m| m.target.clone()))
                                .or_else(|| anchor.map(|a| format!("#{a}")));
                        }
                        "w:commentReference" if ppr_depth == 0 => {
                            if is_visible_in_view(self.opts.view, del_depth, ins_depth)
                                && let Some(cid) = wordx_span::attr_value_strict(e, "w:id")
                                && self.emit_comment_ref(
                                    &cid,
                                    &mut out,
                                    &mut hyperlink_buf,
                                    in_hyperlink,
                                )
                            {
                                only_display_math = false;
                                has_non_code_rich_elems = true;
                            }
                        }
                        "w:r" if ppr_depth == 0 => {
                            in_run = true;
                            rpr_depth = 0;
                            rpr_change_depth = 0;
                            cur_rpr = RunProps::default();
                            run_fld_begin = false;
                            run_fld_sep = false;
                            run_fld_end = false;
                        }
                        "w:rPr" if in_run => rpr_depth += 1,
                        "w:rPrChange" if in_run && rpr_depth > 0 => rpr_change_depth += 1,
                        "w:rStyle" | "w:b" | "w:i" | "w:strike" | "w:rFonts" | "w:vertAlign"
                            if in_run && rpr_depth == 1 && rpr_change_depth == 0 =>
                        {
                            self.apply_rpr_tag_props(e.name().as_ref(), e, del_depth, &mut cur_rpr);
                        }
                        "w:drawing" | "w:pict" if in_run => {
                            drawing_depth += 1;
                            if is_visible_in_view(self.opts.view, del_depth, ins_depth) {
                                has_non_code_rich_elems = true;
                            }
                            pending_alt.clear();
                            pending_img_rid = None;
                        }
                        "wp:docPr" if drawing_depth > 0 => {
                            pending_alt = wordx_span::attr_value_strict(e, "descr")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| wordx_span::attr_value_strict(e, "name"))
                                .unwrap_or_default();
                        }
                        "a:blip" if drawing_depth > 0 => {
                            pending_img_rid = wordx_span::attr_value_strict(e, "r:embed")
                                .or_else(|| wordx_span::attr_value_strict(e, "r:link"));
                        }
                        "v:imagedata" if drawing_depth > 0 => {
                            pending_img_rid = wordx_span::attr_value_strict(e, "r:id");
                        }
                        "w:t" if in_run && drawing_depth == 0 => in_wt = true,
                        "w:delText" if in_run && drawing_depth == 0 => in_del_text = true,
                        "w:instrText" if in_run => in_instr = true,
                        "w:fldChar" if in_run => {
                            if let Some(ft) = wordx_span::attr_value_strict(e, "w:fldCharType") {
                                match ft.as_str() {
                                    "begin" => run_fld_begin = true,
                                    "separate" => run_fld_sep = true,
                                    "end" => run_fld_end = true,
                                    _ => {}
                                }
                            }
                        }
                        "w:footnoteReference" | "w:endnoteReference"
                            if in_run
                                && is_visible_in_view(self.opts.view, del_depth, ins_depth)
                                && self.emit_note_ref(
                                    e,
                                    e.name().as_ref() == "w:endnoteReference",
                                    &mut out,
                                    &mut hyperlink_buf,
                                    in_hyperlink,
                                ) =>
                        {
                            only_display_math = false;
                            has_non_code_rich_elems = true;
                        }
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth > 0 || txbx_depth > 0 || math_depth > 0 {
                        continue;
                    }
                    match e.name().as_ref() {
                        "w:pStyle" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            style_id = wordx_span::attr_value_strict(e, "w:val");
                        }
                        "w:outlineLvl" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|v| v.trim().parse::<u8>().ok())
                            {
                                inline_outline_lvl = Some((v <= 8).then_some(v + 1));
                            }
                        }
                        "w:left" if in_pbdr && ppr_change_depth == 0 => {
                            if wordx_span::attr_value_strict(e, "w:val").is_none_or(|v| {
                                !v.eq_ignore_ascii_case("none") && !v.eq_ignore_ascii_case("nil")
                            }) {
                                p_bdr_left = true;
                            }
                        }
                        "w:ind" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            ind_left_twips = wordx_span::attr_value_strict(e, "w:left")
                                .and_then(|s| s.parse().ok());
                        }
                        "w:jc" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            jc_val = wordx_span::attr_value_strict(e, "w:val");
                        }
                        "w:numId" if in_num_pr && ppr_change_depth == 0 => {
                            num_id = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|s| s.parse().ok());
                        }
                        "w:ilvl" if in_num_pr && ppr_change_depth == 0 => {
                            ilvl = wordx_span::attr_value_strict(e, "w:val")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                        }
                        "w:rStyle" | "w:b" | "w:i" | "w:strike" | "w:rFonts" | "w:vertAlign"
                            if in_run && rpr_depth == 1 && rpr_change_depth == 0 =>
                        {
                            self.apply_rpr_tag_props(e.name().as_ref(), e, del_depth, &mut cur_rpr);
                        }
                        "wp:docPr" if drawing_depth > 0 => {
                            pending_alt = wordx_span::attr_value_strict(e, "descr")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| wordx_span::attr_value_strict(e, "name"))
                                .unwrap_or_default();
                        }
                        "a:blip" if drawing_depth > 0 => {
                            pending_img_rid = wordx_span::attr_value_strict(e, "r:embed")
                                .or_else(|| wordx_span::attr_value_strict(e, "r:link"));
                        }
                        "v:imagedata" if drawing_depth > 0 => {
                            pending_img_rid = wordx_span::attr_value_strict(e, "r:id");
                        }
                        "w:fldChar" if in_run => {
                            if let Some(ft) = wordx_span::attr_value_strict(e, "w:fldCharType") {
                                match ft.as_str() {
                                    "begin" => run_fld_begin = true,
                                    "separate" => run_fld_sep = true,
                                    "end" => run_fld_end = true,
                                    _ => {}
                                }
                            }
                        }
                        "w:commentReference" if ppr_depth == 0 => {
                            if is_visible_in_view(self.opts.view, del_depth, ins_depth)
                                && let Some(cid) = wordx_span::attr_value_strict(e, "w:id")
                                && self.emit_comment_ref(
                                    &cid,
                                    &mut out,
                                    &mut hyperlink_buf,
                                    in_hyperlink,
                                )
                            {
                                only_display_math = false;
                                has_non_code_rich_elems = true;
                            }
                        }
                        "w:footnoteReference" | "w:endnoteReference" if in_run => {
                            if is_visible_in_view(self.opts.view, del_depth, ins_depth)
                                && self.emit_note_ref(
                                    e,
                                    e.name().as_ref() == "w:endnoteReference",
                                    &mut out,
                                    &mut hyperlink_buf,
                                    in_hyperlink,
                                )
                            {
                                only_display_math = false;
                                has_non_code_rich_elems = true;
                            }
                        }
                        "w:tab" if in_run => {
                            if is_visible_in_view(self.opts.view, del_depth, ins_depth) {
                                if in_hyperlink {
                                    hyperlink_buf.push(' ');
                                } else {
                                    out.push(' ');
                                    raw_out.push('\t');
                                }
                            }
                        }
                        "w:br" | "w:cr" if in_run => {
                            let is_page = wordx_span::attr_value_strict(e, "w:type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("page"));
                            if !is_page && is_visible_in_view(self.opts.view, del_depth, ins_depth)
                            {
                                if in_hyperlink {
                                    hyperlink_buf.push_str("  \n");
                                } else {
                                    out.push_str("  \n");
                                    raw_out.push('\n');
                                }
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
                        saw_visible_text = true;
                        if !cur_rpr.code {
                            all_runs_monospace = false;
                        }
                    }
                    if in_hyperlink {
                        hyperlink_buf.push_str(&s);
                    } else {
                        raw_out.push_str(&s);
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
                            saw_visible_text = true;
                            if !cur_rpr.code {
                                all_runs_monospace = false;
                            }
                        }
                        if in_hyperlink {
                            hyperlink_buf.push_str(&s);
                        } else {
                            raw_out.push_str(&s);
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
                        if math_depth == 0 && math_visible {
                            let omml = &para_xml[math_start..ev_end];
                            let readable = extract_readable_math(omml).trim().to_string();
                            self.math_count += 1;
                            if !readable.is_empty() {
                                if math_is_display {
                                    has_any_display_math = true;
                                    last_display_latex = readable.clone();
                                    out.push_str(&format!("$${readable}$$"));
                                } else {
                                    only_display_math = false;
                                    if in_hyperlink {
                                        hyperlink_buf.push_str(&format!("${readable}$"));
                                    } else {
                                        out.push_str(&format!("${readable}$"));
                                    }
                                }
                            }
                        }
                        continue;
                    }

                    match qn.as_ref() {
                        "w:pPrChange" if ppr_change_depth > 0 => ppr_change_depth -= 1,
                        "w:pPr" if !in_run => {
                            ppr_depth = ppr_depth.saturating_sub(1);
                            if ppr_depth == 0 {
                                in_num_pr = false;
                                in_pbdr = false;
                            }
                        }
                        "w:pBdr" if ppr_change_depth == 0 => in_pbdr = false,
                        "w:numPr" if ppr_change_depth == 0 => in_num_pr = false,
                        "w:ins" | "w:moveTo" if ppr_depth == 0 => {
                            if self.opts.view == MarkdownView::Markup && ins_depth == 1 {
                                if in_hyperlink {
                                    hyperlink_buf.push_str("++");
                                } else {
                                    out.push_str("++");
                                }
                            }
                            ins_depth = ins_depth.saturating_sub(1);
                        }
                        "w:del" | "w:moveFrom" if ppr_depth == 0 => {
                            if self.opts.view == MarkdownView::Markup && del_depth == 1 {
                                if in_hyperlink {
                                    hyperlink_buf.push_str("~~");
                                } else {
                                    out.push_str("~~");
                                }
                            }
                            del_depth = del_depth.saturating_sub(1);
                        }
                        "w:hyperlink" if ppr_depth == 0 => {
                            in_hyperlink = false;
                            let target = hyperlink_target.take();
                            if hyperlink_visible {
                                only_display_math = false;
                                let link_md = match target {
                                    Some(tgt) => format!("[{hyperlink_buf}]({tgt})"),
                                    None => hyperlink_buf.clone(),
                                };
                                out.push_str(&link_md);
                            }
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
                            rpr_depth = 0;
                            rpr_change_depth = 0;
                            in_wt = false;
                            in_del_text = false;
                            in_instr = false;
                        }
                        "w:rPrChange" if in_run => {
                            rpr_change_depth = rpr_change_depth.saturating_sub(1);
                        }
                        "w:rPr" if in_run => rpr_depth = rpr_depth.saturating_sub(1),
                        "w:drawing" | "w:pict" if drawing_depth > 0 => {
                            drawing_depth -= 1;
                            if drawing_depth == 0 {
                                if is_visible_in_view(self.opts.view, del_depth, ins_depth)
                                    && let Some(rid) = pending_img_rid.take()
                                {
                                    let img_md =
                                        self.resolve_or_extract_image(&rid, &pending_alt)?;
                                    if in_hyperlink {
                                        hyperlink_buf.push_str(&img_md);
                                    } else {
                                        out.push_str(&img_md);
                                    }
                                    only_display_math = false;
                                }
                                pending_img_rid = None;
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

        let is_code_style = style_id.as_deref().is_some_and(|sid| {
            self.style_roles.get(sid) == Some(&StyleBlockRole::Code)
                || classify_style_role("paragraph", sid) == Some(StyleBlockRole::Code)
        });
        let is_quote_style = style_id.as_deref().is_some_and(|sid| {
            self.style_roles.get(sid) == Some(&StyleBlockRole::Quote)
                || classify_style_role("paragraph", sid) == Some(StyleBlockRole::Quote)
        });

        let trimmed = out.trim();
        if trimmed.is_empty() {
            if !in_table_cell && is_code_style {
                return Ok((
                    Some(ExportBlock::CodeBlock {
                        lang: infer_code_lang(style_id.as_deref()),
                        line: String::new(),
                    }),
                    jc_val,
                ));
            }
            return Ok((None, jc_val));
        }

        if in_table_cell {
            return Ok((Some(ExportBlock::Paragraph(trimmed.to_string())), jc_val));
        }

        if has_any_display_math && only_display_math && !last_display_latex.is_empty() {
            return Ok((Some(ExportBlock::DisplayMath(last_display_latex)), jc_val));
        }

        // Heading detection: inline outlineLvl -> styles.xml -> styleId alias heuristic.
        let style_lvl = style_id
            .as_deref()
            .and_then(|sid| match self.style_headings.get(sid) {
                Some(&explicit) => explicit,
                None => infer_heading_level_from_name(sid),
            });
        let effective_lvl = match inline_outline_lvl {
            Some(lvl) => lvl,
            None => style_lvl,
        };
        if let Some(lvl) = effective_lvl {
            return Ok((
                Some(ExportBlock::Heading(lvl.clamp(1, 6), trimmed.to_string())),
                jc_val,
            ));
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
            if !ordered && let Some((checked, task_rest)) = parse_task_prefix(trimmed) {
                return Ok((
                    Some(ExportBlock::TaskItem {
                        level: ilvl,
                        checked,
                        text: task_rest.to_string(),
                    }),
                    jc_val,
                ));
            }
            return Ok((
                Some(ExportBlock::ListItem {
                    level: ilvl,
                    ordered,
                    num_id: nid,
                    text: trimmed.to_string(),
                }),
                jc_val,
            ));
        }

        if is_quote_style || (p_bdr_left && ind_left_twips.unwrap_or(0) > 0) {
            let depth = ind_left_twips
                .map(|tw| (tw / 720).clamp(1, 4) as u8)
                .unwrap_or(1);
            return Ok((
                Some(ExportBlock::Blockquote {
                    depth,
                    text: strip_callout_bold_prefix(trimmed),
                }),
                jc_val,
            ));
        }

        if is_code_style || (saw_visible_text && all_runs_monospace && !has_non_code_rich_elems) {
            return Ok((
                Some(ExportBlock::CodeBlock {
                    lang: infer_code_lang(style_id.as_deref()),
                    line: raw_out.trim_end_matches(&['\r', '\n'][..]).to_string(),
                }),
                jc_val,
            ));
        }

        if !has_any_display_math && let Some((checked, task_rest)) = parse_task_prefix(trimmed) {
            let level = ind_left_twips
                .map(|tw| (tw.saturating_sub(360) / 360).min(6) as u8)
                .unwrap_or(0);
            return Ok((
                Some(ExportBlock::TaskItem {
                    level,
                    checked,
                    text: task_rest.to_string(),
                }),
                jc_val,
            ));
        }

        Ok((Some(ExportBlock::Paragraph(trimmed.to_string())), jc_val))
    }

    fn render_table_markdown(
        &mut self,
        doc_xml: &str,
        tbl_span: ByteSpan,
    ) -> Result<Option<String>, ReviewError> {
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

        let mut col_aligns: Vec<&'static str> = vec!["---"; col_count];
        let mut lines = Vec::with_capacity(rows.len() + 1);
        for (r_idx, r) in rows.iter().enumerate() {
            let mut cols = Vec::with_capacity(col_count);
            let mut c_pos = 0usize;
            for c in &r.cells {
                let mut cell_parts = Vec::new();
                let mut cell_jc: Option<String> = None;
                for &p_span in &c.paragraph_spans {
                    let (rendered, jc) =
                        self.render_paragraph_inner(p_span.slice(doc_xml), true)?;
                    if cell_jc.is_none() {
                        cell_jc = jc;
                    }
                    if let Some(ExportBlock::Paragraph(txt)) = rendered
                        && !txt.is_empty()
                    {
                        cell_parts.push(txt);
                    }
                }
                if r_idx == 0
                    && c_pos < col_count
                    && let Some(ref jc) = cell_jc
                {
                    col_aligns[c_pos] = match jc.trim().to_ascii_lowercase().as_str() {
                        "left" | "start" => ":---",
                        "center" => ":---:",
                        "right" | "end" => "---:",
                        _ => "---",
                    };
                }
                let joined = cell_parts.join("<br>");
                cols.push(sanitize_cell(&joined));
                c_pos += 1;
                for _ in 1..c.grid_span {
                    cols.push(String::new());
                    c_pos += 1;
                }
            }
            while cols.len() < col_count {
                cols.push(String::new());
            }
            lines.push(format!("| {} |", cols.join(" | ")));
            if r_idx == 0 {
                lines.push(format!("| {} |", col_aligns.join(" | ")));
            }
        }
        Ok(Some(lines.join("\n")))
    }
}

/// Exports a `.docx` package into high-fidelity GitHub-Flavored Markdown (GFM) using
/// [`ExportMarkdownExtOptions`] (supporting blockquotes, fenced code blocks, rich table cells,
/// `include_comments`, and `para_range` section scoping), streaming extracted `word/media/*`
/// assets directly to `media_sink` for low RSS without buffering payloads in memory.
pub fn export_markdown_with_ext_opts<P: MergePackageRead>(
    pkg: &P,
    opts: &ExportMarkdownExtOptions,
    media_sink: &mut dyn FnMut(&str, &[u8]) -> Result<(), ReviewError>,
) -> Result<ExportMarkdownResult, ReviewError> {
    export_markdown_impl(pkg, opts, media_sink)
}

fn export_markdown_impl<P: MergePackageRead>(
    pkg: &P,
    ext_opts: &ExportMarkdownExtOptions,
    media_sink: &mut dyn FnMut(&str, &[u8]) -> Result<(), ReviewError>,
) -> Result<ExportMarkdownResult, ReviewError> {
    let opts = &ext_opts.base;
    let doc_xml = pkg.read_part_string("word/document.xml")?;
    let idx = DocumentIndex::parse(&doc_xml)?;

    if let Some((r_start, r_end)) = ext_opts.para_range
        && r_start > r_end
    {
        return Err(ReviewError::Edit(format!(
            "invalid para_range ({r_start}, {r_end}): start > end"
        )));
    }

    let (style_headings, style_roles) = if pkg.has_part("word/styles.xml") {
        let sxml = pkg.read_part_string("word/styles.xml")?;
        parse_styles_info(&sxml)
    } else {
        (HashMap::new(), HashMap::new())
    };
    let numbering_lookup = if pkg.has_part("word/numbering.xml") {
        let nxml = pkg.read_part_string("word/numbering.xml")?;
        parse_numbering_lookup(&nxml)?
    } else {
        NumberingLookup::default()
    };
    let mut rels_map = HashMap::new();
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rxml = pkg.read_part_string("word/_rels/document.xml.rels")?;
        for r in parse_rels(&rxml)? {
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

    let mut comments_ordered: Vec<CommentItem> = Vec::new();
    let mut comments_map: HashMap<String, CommentItem> = HashMap::new();
    if ext_opts.include_comments && pkg.has_part("word/comments.xml") {
        let cxml = pkg.read_part_string("word/comments.xml")?;
        let cext = if pkg.has_part("word/commentsExtended.xml") {
            Some(pkg.read_part_string("word/commentsExtended.xml")?)
        } else {
            None
        };
        let parsed = parse_comments_full(&cxml, &doc_xml, cext.as_deref())?;
        for c in parsed {
            let in_scope = match ext_opts.para_range {
                Some((r_start, r_end)) => c.para_idx.is_some_and(|pi| pi >= r_start && pi <= r_end),
                None => true,
            };
            if in_scope {
                comments_map.insert(c.id.clone(), c.clone());
                comments_ordered.push(c);
            }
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

    if let Some((r_start, r_end)) = ext_opts.para_range {
        if idx.paragraphs.is_empty() || r_start >= idx.paragraphs.len() {
            top_spans.clear();
        } else {
            let end_clamped = r_end.min(idx.paragraphs.len() - 1);
            let scoped_paras = &idx.paragraphs[r_start..=end_clamped];
            top_spans.retain(|&(is_tbl, span)| {
                if is_tbl {
                    let pos = scoped_paras.partition_point(|p| p.span.start < span.start);
                    scoped_paras
                        .get(pos)
                        .is_some_and(|p| p.span.end <= span.end)
                } else {
                    scoped_paras
                        .binary_search_by_key(&span.start, |p| p.span.start)
                        .is_ok()
                }
            });
        }
    }

    let mut ctx = ExportCtx {
        pkg,
        opts,
        style_headings: &style_headings,
        style_roles: &style_roles,
        numbering_lookup: &numbering_lookup,
        rels_map: &rels_map,
        comments_map: &comments_map,
        include_comments: ext_opts.include_comments,
        referenced_comments: BTreeSet::new(),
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
            if let Some(tbl_md) = ctx.render_table_markdown(&doc_xml, span)? {
                tables_exported += 1;
                blocks.push(ExportBlock::Table(tbl_md));
            }
        } else if let Some(blk) = ctx.render_paragraph(span.slice(&doc_xml))? {
            match &blk {
                ExportBlock::Heading(_, _) => headings_exported += 1,
                ExportBlock::ListItem { .. } | ExportBlock::TaskItem { .. } => lists_exported += 1,
                ExportBlock::Paragraph(_)
                | ExportBlock::DisplayMath(_)
                | ExportBlock::Blockquote { .. }
                | ExportBlock::CodeBlock { .. } => paragraphs_exported += 1,
                ExportBlock::Table(_) => {}
            }
            blocks.push(blk);
        }
    }

    let mut sections: Vec<String> = Vec::new();
    if opts.frontmatter
        && let Some(fm) = build_yaml_frontmatter(pkg)?
    {
        sections.push(fm);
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
            ExportBlock::Blockquote { depth, text } => {
                let prefix = "> ".repeat(*depth as usize);
                let quoted_lines: Vec<String> = text
                    .split('\n')
                    .map(|l| {
                        let clean = l.trim_end_matches(&['\r', ' '][..]);
                        if clean.is_empty() {
                            prefix.trim_end().to_string()
                        } else {
                            format!("{prefix}{clean}")
                        }
                    })
                    .collect();
                sections.push(quoted_lines.join("\n"));
                i += 1;
            }
            ExportBlock::CodeBlock { lang, line } => {
                let block_lang = lang.clone();
                let mut code_lines = vec![line.as_str()];
                i += 1;
                while i < blocks.len() {
                    if let ExportBlock::CodeBlock {
                        lang: next_lang,
                        line: next_line,
                    } = &blocks[i]
                        && (*next_lang == block_lang || next_lang.is_none())
                    {
                        code_lines.push(next_line.as_str());
                        i += 1;
                        continue;
                    }
                    break;
                }
                while code_lines.last().is_some_and(|l| l.is_empty()) && code_lines.len() > 1 {
                    code_lines.pop();
                }
                let fence = if code_lines.iter().any(|l| l.contains("```")) {
                    "````"
                } else {
                    "```"
                };
                let lang_suffix = block_lang.as_deref().unwrap_or("");
                sections.push(format!(
                    "{fence}{lang_suffix}\n{}\n{fence}",
                    code_lines.join("\n")
                ));
            }
            ExportBlock::Paragraph(txt) | ExportBlock::Table(txt) => {
                sections.push(txt.clone());
                i += 1;
            }
            ExportBlock::ListItem { .. } | ExportBlock::TaskItem { .. } => {
                let mut lines = Vec::new();
                while i < blocks.len() {
                    match &blocks[i] {
                        ExportBlock::ListItem {
                            level,
                            ordered,
                            num_id,
                            text,
                        } => {
                            let indent = "  ".repeat(*level as usize);
                            if *ordered {
                                let cnt = list_counters.entry((*num_id, *level)).or_insert(0);
                                *cnt += 1;
                                lines.push(format!("{indent}{cnt}. {text}"));
                            } else {
                                lines.push(format!("{indent}- {text}"));
                            }
                            i += 1;
                        }
                        ExportBlock::TaskItem {
                            level,
                            checked,
                            text,
                        } => {
                            let indent = "  ".repeat(*level as usize);
                            let mark = if *checked { "x" } else { " " };
                            if text.is_empty() {
                                lines.push(format!("{indent}- [{mark}]"));
                            } else {
                                lines.push(format!("{indent}- [{mark}] {text}"));
                            }
                            i += 1;
                        }
                        _ => break,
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

    if ext_opts.include_comments && !comments_ordered.is_empty() {
        let unreferenced: Vec<String> = comments_ordered
            .iter()
            .filter(|c| !ctx.referenced_comments.contains(&c.id))
            .map(|c| {
                let clean = c.text.replace('\r', "").replace('\n', " ");
                format!("- [comment #{} by {}: {}]", c.id, c.author, clean)
            })
            .collect();
        if !unreferenced.is_empty() {
            sections.push(format!("## Comments\n\n{}", unreferenced.join("\n")));
        }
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
    })
}

// ---------- Markdown -> OOXML blocks & PatchSet appending ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl CalloutKind {
    fn parse_tag(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "NOTE" => Some(Self::Note),
            "TIP" => Some(Self::Tip),
            "IMPORTANT" => Some(Self::Important),
            "WARNING" => Some(Self::Warning),
            "CAUTION" => Some(Self::Caution),
            _ => None,
        }
    }

    fn style_tokens(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Note => ("0969DA", "EDF4FC", "[!NOTE]"),
            Self::Tip => ("1A7F37", "EBF7EE", "[!TIP]"),
            Self::Important => ("8250DF", "F5F0FC", "[!IMPORTANT]"),
            Self::Warning => ("9A6700", "FDF6E3", "[!WARNING]"),
            Self::Caution => ("CF222E", "FCEEEF", "[!CAUTION]"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableColAlign {
    Default,
    Left,
    Center,
    Right,
}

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
    TaskItem {
        checked: bool,
        level: u8,
        text: String,
    },
    Table {
        alignments: Vec<TableColAlign>,
        rows: Vec<Vec<String>>,
    },
    Blockquote {
        depth: u8,
        text: String,
    },
    Callout {
        kind: CalloutKind,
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
    FootnoteRef(String),
    Math(String),
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push(' '),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return t[1..t.len() - 1].replace("''", "'");
    }
    if let Some(hash_pos) = t.find(" #") {
        return t[..hash_pos].trim().to_string();
    }
    t.to_string()
}

fn parse_yaml_inline_list(raw: &str) -> Option<String> {
    let t = raw.trim();
    if !(t.starts_with('[') && t.ends_with(']')) {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in inner.chars() {
        if let Some(q) = quote {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if q == '"' && c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            cur.push(c);
        } else if c == ',' {
            let item = unquote_yaml_scalar(&cur);
            if !item.is_empty() {
                items.push(item);
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    let last = unquote_yaml_scalar(&cur);
    if !last.is_empty() {
        items.push(last);
    }
    Some(items.join(", "))
}

fn is_valid_yaml_key(k: &str) -> bool {
    !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parses an optional leading YAML frontmatter (`--- ... ---`) block, returning
/// `(Some(metadata), body_slice)` when valid YAML frontmatter is present or
/// `(None, original_without_bom)` otherwise.
pub fn parse_yaml_frontmatter(input: &str) -> (Option<ParsedFrontmatter>, &str) {
    let stripped = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let Some(first_nl) = stripped.find('\n') else {
        return (None, stripped);
    };
    let first_line = stripped[..first_nl].trim_end_matches('\r').trim_end();
    if first_line != "---" {
        return (None, stripped);
    }

    let mut pos = first_nl + 1;
    let mut close_end: Option<usize> = None;
    let mut inner_lines: Vec<&str> = Vec::new();

    while pos <= stripped.len() {
        let rest = &stripped[pos..];
        let line_end = rest.find('\n').map(|n| pos + n).unwrap_or(stripped.len());
        let raw_line = stripped[pos..line_end].trim_end_matches('\r');
        let next_pos = if line_end < stripped.len() {
            line_end + 1
        } else {
            stripped.len() + 1
        };
        let t = raw_line.trim();
        if t == "---" || t == "..." {
            close_end = Some(if line_end < stripped.len() {
                line_end + 1
            } else {
                line_end
            });
            break;
        }
        inner_lines.push(raw_line);
        pos = next_pos;
    }

    let Some(body_start) = close_end else {
        return (None, stripped);
    };

    let mut fm = ParsedFrontmatter::default();
    let mut saw_key = false;
    let mut current_list_key: Option<String> = None;
    let mut current_list_vals: Vec<String> = Vec::new();

    let flush_list =
        |fm: &mut ParsedFrontmatter, list_key: &mut Option<String>, list_vals: &mut Vec<String>| {
            if let Some(k) = list_key.take() {
                let joined = std::mem::take(list_vals).join(", ");
                if !joined.is_empty() {
                    assign_frontmatter_key(fm, &k, joined);
                }
            } else {
                list_vals.clear();
            }
        };

    for raw in &inner_lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(after_dash) = trimmed.strip_prefix("- ") {
            if current_list_key.is_some() {
                let item = unquote_yaml_scalar(after_dash);
                if !item.is_empty() {
                    current_list_vals.push(item);
                }
                continue;
            }
            return (None, stripped);
        }
        if (raw.starts_with(' ') || raw.starts_with('\t')) && current_list_key.is_some() {
            current_list_vals.push(unquote_yaml_scalar(trimmed));
            continue;
        }
        let Some((k_raw, v_raw)) = raw.split_once(':') else {
            return (None, stripped);
        };
        let key = k_raw.trim();
        if !is_valid_yaml_key(key) {
            return (None, stripped);
        }
        flush_list(&mut fm, &mut current_list_key, &mut current_list_vals);
        saw_key = true;
        let v_trim = v_raw.trim();
        if v_trim.is_empty() {
            current_list_key = Some(key.to_string());
        } else if let Some(joined) = parse_yaml_inline_list(v_trim) {
            if !joined.is_empty() {
                assign_frontmatter_key(&mut fm, key, joined);
            }
        } else {
            let scalar = unquote_yaml_scalar(v_trim);
            if !scalar.is_empty() {
                assign_frontmatter_key(&mut fm, key, scalar);
            }
        }
    }
    flush_list(&mut fm, &mut current_list_key, &mut current_list_vals);

    if !saw_key {
        return (None, stripped);
    }

    (Some(fm), &stripped[body_start..])
}

fn assign_frontmatter_key(fm: &mut ParsedFrontmatter, key: &str, val: String) {
    match key.to_ascii_lowercase().as_str() {
        "title" => fm.title = Some(val),
        "author" | "authors" | "creator" => fm.author = Some(val),
        "subject" => fm.subject = Some(val),
        "description" | "abstract" | "summary" => fm.description = Some(val),
        "keywords" | "tags" => fm.keywords = Some(val),
        _ => {
            fm.extra.insert(key.to_string(), val);
        }
    }
}

fn parse_footnote_def_line(line: &str) -> Option<(&str, &str)> {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    if leading > 3 {
        return None;
    }
    let rest = &line[leading..];
    let after_open = rest.strip_prefix("[^")?;
    let close_idx = after_open.find("]:")?;
    let id = &after_open[..close_idx];
    if id.is_empty()
        || id
            .chars()
            .any(|c| c.is_whitespace() || c == '[' || c == ']')
    {
        return None;
    }
    let body = after_open[close_idx + 2..].trim();
    Some((id, body))
}

fn extract_footnote_defs<'a>(body_md: &'a str) -> (BTreeMap<String, String>, Vec<&'a str>) {
    let lines: Vec<&'a str> = body_md.lines().collect();
    let mut defs = BTreeMap::new();
    let mut kept: Vec<&'a str> = Vec::with_capacity(lines.len());

    let mut in_code_fence = false;
    let mut code_fence_char = '`';
    let mut in_math_fence = false;
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if !in_math_fence {
            if !in_code_fence && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
                in_code_fence = true;
                code_fence_char = if trimmed.starts_with("~~~") { '~' } else { '`' };
                kept.push(line);
                i += 1;
                continue;
            } else if in_code_fence {
                let marker = if code_fence_char == '~' { "~~~" } else { "```" };
                if line.trim_start().starts_with(marker) {
                    in_code_fence = false;
                }
                kept.push(line);
                i += 1;
                continue;
            }
        }

        if trimmed.starts_with("$$") {
            if !(trimmed.len() > 4 && trimmed.ends_with("$$")) {
                in_math_fence = !in_math_fence;
            }
            kept.push(line);
            i += 1;
            continue;
        }
        if in_math_fence {
            kept.push(line);
            i += 1;
            continue;
        }

        if let Some((id, first_body)) = parse_footnote_def_line(line) {
            let mut parts = Vec::new();
            if !first_body.is_empty() {
                parts.push(first_body.to_string());
            }
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                if next.starts_with("  ") || next.starts_with('\t') {
                    let nt = next.trim();
                    if !nt.is_empty() {
                        parts.push(nt.to_string());
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            defs.insert(id.to_string(), parts.join(" "));
            continue;
        }

        kept.push(line);
        i += 1;
    }

    (defs, kept)
}

fn parse_callout_tag_prefix(first_line: &str) -> Option<(CalloutKind, &str)> {
    let trimmed = first_line.trim_start();
    let after_open = trimmed.strip_prefix("[!")?;
    let close_idx = after_open.find(']')?;
    let kind_raw = &after_open[..close_idx];
    let kind = CalloutKind::parse_tag(kind_raw)?;
    let rest = &after_open[close_idx + 1..];
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some((kind, rest.trim()))
}

#[cfg(test)]
fn parse_md_blocks(input: &str) -> Vec<MdBlock> {
    parse_md_document(input).2
}

fn parse_md_document(
    input: &str,
) -> (
    Option<ParsedFrontmatter>,
    BTreeMap<String, String>,
    Vec<MdBlock>,
) {
    let (frontmatter, body_md) = parse_yaml_frontmatter(input);
    let (footnote_defs, lines) = extract_footnote_defs(body_md);
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block ``` or ~~~
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence_char = if trimmed.starts_with("~~~") { '~' } else { '`' };
            let close_marker = if fence_char == '~' { "~~~" } else { "```" };
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with(close_marker) {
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

        // Callout or Blockquote > ...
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
                if depth == 1
                    && let Some((kind, first_rest)) = parse_callout_tag_prefix(&quote_lines[0])
                {
                    let mut body_parts = Vec::new();
                    if !first_rest.is_empty() {
                        body_parts.push(first_rest.to_string());
                    }
                    for extra_line in quote_lines.iter().skip(1) {
                        body_parts.push(extra_line.clone());
                    }
                    blocks.push(MdBlock::Callout {
                        kind,
                        text: body_parts.join(" "),
                    });
                    continue;
                }
                blocks.push(MdBlock::Blockquote {
                    depth,
                    text: quote_lines.join(" "),
                });
            }
            continue;
        }

        // GFM Pipe Table (header row + | --- | separator)
        if trimmed.starts_with('|')
            && i + 1 < lines.len()
            && let Some(alignments) = parse_pipe_alignments(lines[i + 1].trim())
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
            blocks.push(MdBlock::Table { alignments, rows });
            continue;
        }

        // GFM Task list item (- [ ] / - [x])
        if let Some((checked, level, task_txt)) = parse_task_line(line) {
            blocks.push(MdBlock::TaskItem {
                checked,
                level,
                text: task_txt.to_string(),
            });
            i += 1;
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
                || nt.starts_with("~~~")
                || nt.starts_with("$$")
                || parse_atx_heading(nt).is_some()
                || is_horizontal_rule(nt)
                || parse_blockquote_line(nt).is_some()
                || parse_task_line(next).is_some()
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

    (frontmatter, footnote_defs, blocks)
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

fn parse_pipe_alignments(line: &str) -> Option<Vec<TableColAlign>> {
    if !line.starts_with('|') {
        return None;
    }
    let cells = split_pipe_row(line);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for c in cells {
        let t = c.trim();
        if t.is_empty() || !t.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) || !t.contains('-') {
            return None;
        }
        let compact: String = t.chars().filter(|ch| !ch.is_whitespace()).collect();
        let left = compact.starts_with(':');
        let right = compact.ends_with(':');
        let core = compact.trim_start_matches(':').trim_end_matches(':');
        if core.is_empty() || !core.chars().all(|ch| ch == '-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => TableColAlign::Center,
            (true, false) => TableColAlign::Left,
            (false, true) => TableColAlign::Right,
            (false, false) => TableColAlign::Default,
        });
    }
    Some(aligns)
}

fn is_pipe_separator(line: &str) -> bool {
    parse_pipe_alignments(line).is_some()
}

fn split_pipe_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && next == '|'
        {
            cur.push('|');
            chars.next();
            continue;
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

fn parse_task_line(line: &str) -> Option<(bool, u8, &str)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    let level = ((leading_spaces / 2) as u8).min(8);
    let rest = &line[leading_spaces..];
    for bullet in ["- ", "* ", "+ "] {
        if let Some(after) = rest.strip_prefix(bullet) {
            let trimmed_after = after.trim_start();
            if let Some(task_body) = trimmed_after.strip_prefix("[ ]")
                && (task_body.is_empty() || task_body.starts_with(char::is_whitespace))
            {
                return Some((false, level, task_body.trim()));
            }
            if let Some(task_body) = trimmed_after
                .strip_prefix("[x]")
                .or_else(|| trimmed_after.strip_prefix("[X]"))
                && (task_body.is_empty() || task_body.starts_with(char::is_whitespace))
            {
                return Some((true, level, task_body.trim()));
            }
        }
    }
    None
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
        if c == '`'
            && let Some(rel) = find_closing_unescaped(&chars[i + 1..], '`')
        {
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
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '$' {
            if let Some(rel) = find_closing_double(&chars[i + 2..], '$') {
                flush(&mut plain, &mut out);
                let latex: String = chars[i + 2..i + 2 + rel].iter().collect();
                out.push(MdInline::Math(latex.trim().to_string()));
                i = i + 2 + rel + 2;
                continue;
            }
            plain.push_str("$$");
            i += 2;
            continue;
        }
        if c == '$'
            && let Some(rel) = find_closing_unescaped(&chars[i + 1..], '$')
        {
            flush(&mut plain, &mut out);
            let latex: String = chars[i + 1..i + 1 + rel].iter().collect();
            out.push(MdInline::Math(latex));
            i = i + 1 + rel + 1;
            continue;
        }
        if c == '!'
            && i + 1 < chars.len()
            && chars[i + 1] == '['
            && let Some(close_bracket) = find_closing_unescaped(&chars[i + 2..], ']')
        {
            let after_b = i + 2 + close_bracket + 1;
            if after_b < chars.len()
                && chars[after_b] == '('
                && let Some(close_paren) = find_closing_unescaped(&chars[after_b + 1..], ')')
            {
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
        if c == '['
            && i + 1 < chars.len()
            && chars[i + 1] == '^'
            && let Some(close_bracket) = find_closing_unescaped(&chars[i + 2..], ']')
        {
            let after_b = i + 2 + close_bracket + 1;
            let id_slice = &chars[i + 2..i + 2 + close_bracket];
            let valid_id = !id_slice.is_empty()
                && !id_slice
                    .iter()
                    .any(|ch| ch.is_whitespace() || *ch == '[' || *ch == ']')
                && chars.get(after_b) != Some(&'(');
            if valid_id {
                flush(&mut plain, &mut out);
                let id: String = id_slice.iter().collect();
                out.push(MdInline::FootnoteRef(id));
                i = after_b;
                continue;
            }
        }
        if c == '['
            && let Some(close_bracket) = find_closing_unescaped(&chars[i + 1..], ']')
        {
            let after_b = i + 1 + close_bracket + 1;
            if after_b < chars.len()
                && chars[after_b] == '('
                && let Some(close_paren) = find_closing_unescaped(&chars[after_b + 1..], ')')
            {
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
        if c == '*'
            && i + 2 < chars.len()
            && chars[i + 1] == '*'
            && chars[i + 2] == '*'
            && let Some(rel) = find_closing_triple(&chars[i + 3..], '*')
        {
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
        if c == '*'
            && i + 1 < chars.len()
            && chars[i + 1] == '*'
            && let Some(rel) = find_closing_double(&chars[i + 2..], '*')
        {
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
        if c == '*'
            && let Some(rel) = find_closing_unescaped(&chars[i + 1..], '*')
        {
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
        if c == '^'
            && let Some(rel) = find_closing_unescaped(&chars[i + 1..], '^')
        {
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
        if c == '~'
            && i + 1 < chars.len()
            && chars[i + 1] == '~'
            && let Some(rel) = find_closing_double(&chars[i + 2..], '~')
        {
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
        if c == '~'
            && !(i + 1 < chars.len() && chars[i + 1] == '~')
            && let Some(rel) = find_closing_unescaped(&chars[i + 1..], '~')
        {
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
        plain.push(c);
        i += 1;
    }
    flush(&mut plain, &mut out);
    out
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

struct FootnoteCollector<'a> {
    defs: &'a BTreeMap<String, String>,
    next_id: u64,
    assigned: HashMap<String, u64>,
    ordered_notes: Vec<(u64, String)>,
}

type MarkdownImageResolverFn<'a> =
    &'a mut dyn FnMut(&str) -> Result<MarkdownImageResolution, ReviewError>;

struct MarkdownImageResolverInput<'a> {
    resolver: MarkdownImageResolverFn<'a>,
    limits: MarkdownImageLimits,
    existing_entries: Vec<String>,
    used_names: HashSet<String>,
    next_doc_pr_id: u64,
}

#[derive(Clone)]
struct CachedEmbeddedImage {
    rid: String,
    info: ImageInfo,
    default_name: Option<String>,
}

struct ImageEmbedContext<'a> {
    resolver: MarkdownImageResolverFn<'a>,
    limits: MarkdownImageLimits,
    total_media_bytes: usize,
    existing_entries: Vec<String>,
    used_names: HashSet<String>,
    next_doc_pr_id: u64,
    max_width_emu: u64,
    cur_ct: &'a mut Option<String>,
    new_media: Vec<(String, Vec<u8>)>,
    cached_by_url: HashMap<String, CachedEmbeddedImage>,
    images_embedded: usize,
    images_skipped: usize,
    image_warnings: Vec<String>,
}

fn url_filename_stem(url: &str) -> Option<&str> {
    let trimmed = url.trim().trim_end_matches(['/', '\\']);
    let file_name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if file_name.is_empty() {
        return None;
    }
    let stem = file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .filter(|s| !s.is_empty())
        .unwrap_or(file_name);
    (!stem.is_empty()).then_some(stem)
}

fn format_image_placeholder_run(
    alt_trimmed: &str,
    url_trimmed: &str,
    base_style: &RunStyle,
) -> String {
    let placeholder = match (alt_trimmed.is_empty(), url_trimmed.is_empty()) {
        (false, false) => format!("[Image: {alt_trimmed} ({url_trimmed})]"),
        (false, true) => format!("[Image: {alt_trimmed}]"),
        (true, false) => format!("[Image: {url_trimmed}]"),
        (true, true) => "[Image]".to_string(),
    };
    RunBuilder::from_style(&placeholder, base_style)
        .italic(true)
        .color("595959")
        .build_xml()
}

fn standalone_local_image(pieces: &[MdInline]) -> Option<(&str, &str)> {
    let mut found: Option<(&str, &str)> = None;
    for piece in pieces {
        match piece {
            MdInline::Text { text, .. } if text.trim().is_empty() => {}
            MdInline::Image { alt, url } if found.is_none() && !is_http_url(url.trim()) => {
                found = Some((alt.as_str(), url.as_str()));
            }
            _ => return None,
        }
    }
    found
}

impl ImageEmbedContext<'_> {
    fn alloc_unique_name(&mut self, requested: &str) -> String {
        let trimmed = requested.trim();
        let base = if trimmed.is_empty() {
            "Figure"
        } else {
            trimmed
        };
        if self.used_names.insert(base.to_string()) {
            return base.to_string();
        }
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base}_{suffix}");
            if self.used_names.insert(candidate.clone()) {
                return candidate;
            }
            suffix += 1;
        }
    }

    fn record_skip(&mut self, reason: String) {
        self.images_skipped += 1;
        self.image_warnings.push(reason);
    }

    fn embed_image_drawing(
        &mut self,
        alt_trimmed: &str,
        url_trimmed: &str,
        links: Option<&mut LinkCollector<'_>>,
    ) -> Result<Option<String>, ReviewError> {
        let Some(lc) = links else {
            self.record_skip(format!(
                "skipped image '{url_trimmed}': missing word/_rels/document.xml.rels"
            ));
            return Ok(None);
        };

        let cached = if let Some(entry) = self.cached_by_url.get(url_trimmed) {
            entry.clone()
        } else {
            let resolved = match (self.resolver)(url_trimmed)? {
                MarkdownImageResolution::Resolved(img) => img,
                MarkdownImageResolution::Skipped { reason } => {
                    self.record_skip(reason);
                    return Ok(None);
                }
            };

            let byte_len = resolved.bytes.len();
            if byte_len > self.limits.max_image_bytes {
                self.record_skip(format!(
                    "skipped image '{url_trimmed}': size {byte_len} bytes exceeds per-image cap of {} bytes",
                    self.limits.max_image_bytes
                ));
                return Ok(None);
            }
            if self.total_media_bytes.saturating_add(byte_len) > self.limits.max_total_media_bytes {
                self.record_skip(format!(
                    "skipped image '{url_trimmed}': adding {byte_len} bytes exceeds total media cap of {} bytes",
                    self.limits.max_total_media_bytes
                ));
                return Ok(None);
            }

            let info = match read_image_info(&resolved.bytes) {
                Ok(info) => info,
                Err(err) => {
                    self.record_skip(format!("skipped image '{url_trimmed}': {err}"));
                    return Ok(None);
                }
            };

            if let Some(ct) = self.cur_ct.take() {
                let (updated_ct, _) = if info.format == ImageFormat::Svg {
                    ensure_svg_content_type(&ct)?
                } else {
                    ensure_image_content_type(&ct, info.format.ext(), info.format.content_type())?
                };
                *self.cur_ct = Some(updated_ct);
            }

            let (media_path, rel_target) =
                next_media_paths(&self.existing_entries, info.format.ext());
            self.existing_entries.push(media_path.clone());

            lc.next_rid += 1;
            let rid = format!("rId{}", lc.next_rid);
            lc.new_rels.push(format!(
                r#"<Relationship Id="{}" Type="{IMAGE_REL_TYPE}" Target="{}"/>"#,
                escape_xml_attr(&rid),
                escape_xml_attr(&rel_target),
            ));

            self.total_media_bytes = self.total_media_bytes.saturating_add(byte_len);
            self.new_media.push((media_path, resolved.bytes));

            let entry = CachedEmbeddedImage {
                rid,
                info,
                default_name: resolved.name,
            };
            self.cached_by_url
                .insert(url_trimmed.to_string(), entry.clone());
            entry
        };

        let (cx_emu, cy_emu) =
            compute_target_emu_with_max_width(&cached.info, None, None, self.max_width_emu);
        let doc_pr_id = self.next_doc_pr_id.max(1);
        // `build_drawing_with_blip_xml` uses `doc_pr_id` for `<wp:docPr>` and `doc_pr_id + 1` for `<pic:cNvPr>`.
        self.next_doc_pr_id = doc_pr_id.saturating_add(2);

        let requested_name = if !alt_trimmed.is_empty() {
            alt_trimmed
        } else if let Some(ref name) = cached.default_name {
            name.as_str()
        } else {
            url_filename_stem(url_trimmed).unwrap_or("Figure")
        };
        let fig_name = self.alloc_unique_name(requested_name);
        let descr = (!alt_trimmed.is_empty()).then_some(alt_trimmed);

        let drawing_xml = if cached.info.format == ImageFormat::Svg {
            build_svg_drawing_xml_with_wrap(
                None,
                &cached.rid,
                cx_emu,
                cy_emu,
                doc_pr_id,
                &fig_name,
                descr,
                FigureWrapMode::Inline,
                FigureHAlign::Center,
            )
        } else {
            build_drawing_xml(
                &cached.rid,
                cx_emu,
                cy_emu,
                doc_pr_id,
                &fig_name,
                descr,
                FigureWrapMode::Inline,
                FigureHAlign::Center,
            )
        };
        self.images_embedded += 1;
        Ok(Some(drawing_xml))
    }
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

fn compile_validated_omml(latex: &str, display: bool) -> Result<String, ReviewError> {
    let kind = if display { "display" } else { "inline" };
    let omml = compile_latex_to_omml(latex, display)
        .map_err(|e| ReviewError::Edit(format!("invalid {kind} math '{latex}': {e}")))?;
    verify_well_formed_xml(&omml)?;
    let expected_root = if display {
        "<m:oMathPara>"
    } else {
        "<m:oMath>"
    };
    if !omml.starts_with(expected_root) {
        return Err(ReviewError::Edit(format!(
            "compiled {kind} math '{latex}' missing expected OMML root"
        )));
    }
    Ok(omml)
}

fn compile_md_inline_to_ooxml(
    text: &str,
    base_style: &RunStyle,
    mut track: Option<&mut TrackChangeBuilder>,
    mut links: Option<&mut LinkCollector<'_>>,
    mut footnotes: Option<&mut FootnoteCollector<'_>>,
    mut images: Option<&mut ImageEmbedContext<'_>>,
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
                let omml = compile_validated_omml(&latex, false)?;
                out.push_str(&omml);
            }
            MdInline::FootnoteRef(label) => {
                if let Some(fc) = footnotes.as_deref_mut()
                    && let Some(def_body) = fc.defs.get(&label)
                {
                    let fid = if let Some(&existing) = fc.assigned.get(&label) {
                        existing
                    } else {
                        let id = fc.next_id;
                        fc.next_id += 1;
                        fc.assigned.insert(label, id);
                        fc.ordered_notes.push((id, def_body.clone()));
                        id
                    };
                    flush_buf(&mut buf, &mut out, &mut track)?;
                    let ref_run = format!(
                        r#"<w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="{fid}"/></w:r>"#
                    );
                    match track.as_deref_mut() {
                        Some(tb) => out.push_str(&tb.wrap_insertion(&ref_run)?),
                        None => out.push_str(&ref_run),
                    }
                    continue;
                }
                let literal = format!("[^{label}]");
                buf.push_str(&RunBuilder::from_style(&literal, base_style).build_xml());
            }
            MdInline::Link { label, url } => {
                let trimmed_url = url.trim();
                if let Some(anchor) = trimmed_url.strip_prefix('#') {
                    if anchor.is_empty() {
                        return Err(ReviewError::Edit("hyperlink anchor cannot be empty".into()));
                    }
                    if anchor.chars().any(char::is_control) {
                        return Err(ReviewError::Edit(
                            "hyperlink anchor must not contain control characters".into(),
                        ));
                    }
                } else {
                    crate::hyperlinks::validate_external_hyperlink_url(trimmed_url)?;
                }
                let mut rb = RunBuilder::from_style(&label, base_style).color("0563C1");
                rb.east_asia_font = base_style.east_asia_font.clone();
                let mut rpr = rb.build_rpr_xml();
                rpr = rpr.replacen("</w:rPr>", r#"<w:u w:val="single"/></w:rPr>"#, 1);
                let sp = space_preserve_attr(&label);
                let esc_lbl = escape_xml_text(&label);
                let run_xml = format!("<w:r>{rpr}<w:t{sp}>{esc_lbl}</w:t></w:r>");
                if let Some(ref mut lc) = links {
                    if let Some(anchor) = trimmed_url.strip_prefix('#') {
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
                            escape_xml_attr(trimmed_url),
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
                    crate::hyperlinks::validate_external_hyperlink_url(url_trimmed)?;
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

                if !is_http_url(url_trimmed)
                    && let Some(ref mut img_ctx) = images
                    && let Some(drawing_xml) = img_ctx.embed_image_drawing(
                        alt_trimmed,
                        url_trimmed,
                        links.as_deref_mut(),
                    )?
                {
                    buf.push_str(&format!("<w:r>{drawing_xml}</w:r>"));
                    continue;
                }

                buf.push_str(&format_image_placeholder_run(
                    alt_trimmed,
                    url_trimmed,
                    base_style,
                ));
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

fn max_footnote_id_in_xml(xml: &str, tag_name: &str) -> u64 {
    let mut reader = Reader::from_str(xml);
    let mut max_id = 0u64;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.name().as_ref() == tag_name
                    && let Some(id) =
                        wordx_span::attr_value_strict(e, "w:id").and_then(|s| s.parse::<u64>().ok())
                {
                    max_id = max_id.max(id);
                }
            }
            _ => {}
        }
    }
    max_id
}

fn build_footnotes_xml_from_notes(
    existing_footnotes_xml: Option<&str>,
    notes: &[(u64, String)],
    base_run_style: &RunStyle,
) -> Result<Option<String>, ReviewError> {
    if notes.is_empty() {
        return Ok(None);
    }
    let mut fragments = String::new();
    for (id, body) in notes {
        let runs = compile_md_inline_to_ooxml(body, base_run_style, None, None, None, None)?;
        fragments.push_str(&format!(
            r#"<w:footnote w:id="{id}"><w:p><w:pPr><w:pStyle w:val="FootnoteText"/></w:pPr><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteRef/></w:r><w:r><w:t xml:space="preserve"> </w:t></w:r>{runs}</w:p></w:footnote>"#
        ));
    }

    let mut result = if let Some(existing) = existing_footnotes_xml {
        if let Some(close_pos) = existing.rfind("</w:footnotes>") {
            let mut p = PatchSet::new();
            p.insert_at(close_pos, fragments);
            p.apply(existing)?
        } else {
            return Err(ReviewError::Xml(
                "missing </w:footnotes> in word/footnotes.xml".to_string(),
            ));
        }
    } else {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:footnote w:type="separator" w:id="-1"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p></w:footnote><w:footnote w:type="continuationSeparator" w:id="0"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:continuationSeparator/></w:r></w:p></w:footnote>{fragments}</w:footnotes>"#
        )
    };

    if result.contains("<m:") {
        result = ensure_doc_xmlns(
            &result,
            "xmlns:m",
            "http://schemas.openxmlformats.org/officeDocument/2006/math",
        )?;
    }
    verify_well_formed_xml(&result)?;
    Ok(Some(result))
}

fn is_empty_placeholder_para(p_xml: &str) -> bool {
    let mut reader = Reader::from_str(p_xml);
    reader.config_mut().trim_text(false);
    let mut in_text = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => return true,
            Err(_) => return false,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:t" => in_text = true,
                "w:delText"
                | "w:drawing"
                | "w:pict"
                | "w:object"
                | "w:altChunk"
                | "m:oMath"
                | "m:oMathPara"
                | "w:sectPr"
                | "w:fldChar"
                | "w:fldSimple"
                | "w:instrText"
                | "w:delInstrText"
                | "w:footnoteReference"
                | "w:endnoteReference"
                | "w:commentReference"
                | "w:commentRangeStart"
                | "w:commentRangeEnd"
                | "w:bookmarkStart"
                | "w:bookmarkEnd"
                | "w:br"
                | "w:cr"
                | "w:sym"
                | "w:noBreakHyphen"
                | "w:softHyphen"
                | "w:ins"
                | "w:del"
                | "w:moveFrom"
                | "w:moveTo" => return false,
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if matches!(
                    e.name().as_ref(),
                    "w:delText"
                        | "w:drawing"
                        | "w:pict"
                        | "w:object"
                        | "w:altChunk"
                        | "m:oMath"
                        | "m:oMathPara"
                        | "w:sectPr"
                        | "w:fldChar"
                        | "w:fldSimple"
                        | "w:instrText"
                        | "w:delInstrText"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:commentReference"
                        | "w:commentRangeStart"
                        | "w:commentRangeEnd"
                        | "w:bookmarkStart"
                        | "w:bookmarkEnd"
                        | "w:br"
                        | "w:cr"
                        | "w:sym"
                        | "w:noBreakHyphen"
                        | "w:softHyphen"
                        | "w:ins"
                        | "w:del"
                        | "w:moveFrom"
                        | "w:moveTo"
                ) {
                    return false;
                }
            }
            Ok(Event::Text(ref e)) if in_text => {
                if !e.xml10_content().trim().is_empty() {
                    return false;
                }
            }
            Ok(Event::CData(ref e)) if in_text => {
                if !e.as_ref().trim().is_empty() {
                    return false;
                }
            }
            Ok(Event::GeneralRef(ref e)) if in_text => {
                if wordx_span::decode_general_ref(e).is_ok_and(|t| !t.trim().is_empty()) {
                    return false;
                }
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == "w:t" => {
                in_text = false;
            }
            _ => {}
        }
    }
}

fn upsert_core_prop_elem(core_xml: &str, tag: &str, value: &str) -> String {
    let escaped = escape_xml_text(value.trim());
    let mut reader = Reader::from_str(core_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut root_qname: Option<String> = None;
    let mut root_end_pos: Option<usize> = None;
    let mut target_inner_start: Option<usize> = None;
    let mut target_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => return core_xml.to_string(),
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if depth == 1 {
                    root_qname = Some(e.name().as_ref().to_string());
                } else if depth == 2 && target_inner_start.is_none() && e.name().as_ref() == tag {
                    target_inner_start = Some(ev_end);
                    target_depth = depth;
                }
            }
            Event::Empty(ref e) => {
                if depth == 0 {
                    let qn = e.name();
                    let rq = qn.as_ref();
                    if let Some(slash) = core_xml[ev_start..ev_end].rfind("/>") {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + slash,
                                end: ev_end,
                            },
                            format!(">\n  <{tag}>{escaped}</{tag}>\n</{rq}>"),
                        );
                        return patches
                            .apply(core_xml)
                            .unwrap_or_else(|_| core_xml.to_string());
                    }
                } else if depth == 1 && target_inner_start.is_none() && e.name().as_ref() == tag {
                    patches.replace(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!("<{tag}>{escaped}</{tag}>"),
                    );
                    return patches
                        .apply(core_xml)
                        .unwrap_or_else(|_| core_xml.to_string());
                }
            }
            Event::End(_) => {
                if let Some(inner_start) = target_inner_start
                    && depth == target_depth
                {
                    patches.replace(
                        ByteSpan {
                            start: inner_start,
                            end: ev_start,
                        },
                        escaped,
                    );
                    return patches
                        .apply(core_xml)
                        .unwrap_or_else(|_| core_xml.to_string());
                }
                if depth == 1 {
                    root_end_pos = Some(ev_start);
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if let Some(pos) = root_end_pos {
        let _ = root_qname;
        patches.insert_at(pos, format!("  <{tag}>{escaped}</{tag}>\n"));
        return patches
            .apply(core_xml)
            .unwrap_or_else(|_| core_xml.to_string());
    }
    core_xml.to_string()
}

fn apply_parsed_frontmatter_to_core_xml(core_xml: &str, fm: &ParsedFrontmatter) -> String {
    let mut out = core_xml.to_string();
    let non_empty = |v: &Option<String>| -> Option<String> {
        v.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if let Some(t) = non_empty(&fm.title) {
        out = upsert_core_prop_elem(&out, "dc:title", &t);
    }
    if let Some(a) = non_empty(&fm.author) {
        out = upsert_core_prop_elem(&out, "dc:creator", &a);
        out = upsert_core_prop_elem(&out, "cp:lastModifiedBy", &a);
    }
    if let Some(s) = non_empty(&fm.subject) {
        out = upsert_core_prop_elem(&out, "dc:subject", &s);
    }
    if let Some(d) = non_empty(&fm.description) {
        out = upsert_core_prop_elem(&out, "dc:description", &d);
    }
    if let Some(k) = non_empty(&fm.keywords) {
        out = upsert_core_prop_elem(&out, "cp:keywords", &k);
    }
    out
}

struct CompiledBlocksOutput {
    xml_out: String,
    updated_num: Option<String>,
    updated_footnotes: Option<String>,
    updated_ct: Option<String>,
    updated_rels: Option<String>,
    new_media: Vec<(String, Vec<u8>)>,
    report: AppendMarkdownExtReport,
}

#[allow(clippy::too_many_arguments)]
fn compile_markdown_blocks(
    markdown: &str,
    styles_xml: Option<&str>,
    numbering_xml: Option<&str>,
    footnotes_xml: Option<&str>,
    ct_xml: Option<&str>,
    rels_xml: Option<&str>,
    base_run_style: &RunStyle,
    base_ppr: &str,
    max_doc_fn_id: u64,
    max_rev_id: u64,
    max_width_emu: u64,
    image_resolver: Option<MarkdownImageResolverInput<'_>>,
    opts: &AppendMarkdownExtOptions,
) -> Result<CompiledBlocksOutput, ReviewError> {
    let (frontmatter, footnote_defs, blocks) = parse_md_document(markdown);
    if blocks.is_empty() {
        return Ok(CompiledBlocksOutput {
            xml_out: String::new(),
            updated_num: None,
            updated_footnotes: None,
            updated_ct: None,
            updated_rels: None,
            new_media: Vec::new(),
            report: AppendMarkdownExtReport {
                base: AppendMarkdownReport {
                    paragraphs_inserted: 0,
                    headings_inserted: 0,
                    lists_inserted: 0,
                    tables_inserted: 0,
                    math_blocks_inserted: 0,
                    track_changes: opts.base.track_changes,
                    numbering_created: false,
                },
                footnotes_inserted: 0,
                callouts_inserted: 0,
                task_items_inserted: 0,
                images_embedded: 0,
                images_skipped: 0,
                image_warnings: Vec::new(),
                frontmatter,
            },
        });
    }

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

    let max_notes_fn_id = footnotes_xml
        .map(|xml| max_footnote_id_in_xml(xml, "w:footnote"))
        .unwrap_or(0);
    let mut footnote_collector = FootnoteCollector {
        defs: &footnote_defs,
        next_id: max_doc_fn_id.max(max_notes_fn_id) + 1,
        assigned: HashMap::new(),
        ordered_notes: Vec::new(),
    };
    let use_footnotes = !footnote_defs.is_empty();

    let date_iso = opts
        .base
        .date_iso
        .clone()
        .unwrap_or_else(crate::time_util::utc_now_iso8601);
    let mut tb = if opts.base.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.base.author,
            &date_iso,
            max_rev_id,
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
    let mut callouts_inserted = 0usize;
    let mut task_items_inserted = 0usize;

    let code_style_id = styles_xml.and_then(|s| resolve_style_id(s, "Code"));
    let quote_style_attr = styles_xml
        .and_then(|s| resolve_style_id(s, "Quote"))
        .map(|sid| format!(r#"<w:pStyle w:val="{}"/>"#, escape_xml_attr(&sid)))
        .unwrap_or_default();

    let (new_media, images_embedded, images_skipped, image_warnings) = {
        let mut image_ctx = image_resolver.map(|input| ImageEmbedContext {
            resolver: input.resolver,
            limits: input.limits,
            total_media_bytes: 0,
            existing_entries: input.existing_entries,
            used_names: input.used_names,
            next_doc_pr_id: input.next_doc_pr_id,
            max_width_emu,
            cur_ct: &mut cur_ct,
            new_media: Vec::new(),
            cached_by_url: HashMap::new(),
            images_embedded: 0,
            images_skipped: 0,
            image_warnings: Vec::new(),
        });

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
                        ppr = inject_ppr_revision_marker(
                            &ppr,
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        );
                    }
                    let runs = compile_md_inline_to_ooxml(
                        &text,
                        base_run_style,
                        tb.as_mut(),
                        link_collector.as_mut(),
                        use_footnotes.then_some(&mut footnote_collector),
                        image_ctx.as_mut(),
                    )?;
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
                MdBlock::DisplayMath { latex } => {
                    math_blocks_inserted += 1;
                    paragraphs_inserted += 1;
                    let omml = compile_validated_omml(&latex, true)?;
                    let ppr = if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        inject_ppr_revision_marker(
                            "<w:pPr/>",
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        )
                    } else {
                        String::new()
                    };
                    xml_out.push_str(&format!("<w:p>{ppr}{omml}</w:p>"));
                }
                MdBlock::CodeBlock { lines } => {
                    let mut code_style = base_run_style.clone();
                    code_style.font = "Courier New".to_string();
                    code_style.east_asia_font = None;
                    let base_code_ppr = if let Some(ref sid) = code_style_id {
                        format!(
                            r#"<w:pPr><w:pStyle w:val="{}"/></w:pPr>"#,
                            escape_xml_attr(sid)
                        )
                    } else {
                        r#"<w:pPr><w:shd w:val="clear" w:color="auto" w:fill="F4F4F4"/></w:pPr>"#
                            .to_string()
                    };
                    let iter_lines: Vec<String> = if lines.is_empty() {
                        vec![String::new()]
                    } else {
                        lines
                    };
                    for line in iter_lines {
                        paragraphs_inserted += 1;
                        let ppr = if let Some(ref mut t) = tb {
                            let pid = t.alloc_id();
                            inject_ppr_revision_marker(
                                &base_code_ppr,
                                "ins",
                                pid,
                                &opts.base.author,
                                &date_iso,
                            )
                        } else {
                            base_code_ppr.clone()
                        };
                        let runs = if line.is_empty() {
                            String::new()
                        } else {
                            let run_xml = RunBuilder::from_style(&line, &code_style).build_xml();
                            match tb.as_mut() {
                                Some(t) => t.wrap_insertion(&run_xml)?,
                                None => run_xml,
                            }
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
                        ppr = inject_ppr_revision_marker(
                            &ppr,
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        );
                    }
                    let runs = compile_md_inline_to_ooxml(
                        &text,
                        base_run_style,
                        tb.as_mut(),
                        link_collector.as_mut(),
                        use_footnotes.then_some(&mut footnote_collector),
                        image_ctx.as_mut(),
                    )?;
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
                MdBlock::TaskItem {
                    checked,
                    level,
                    text,
                } => {
                    lists_inserted += 1;
                    task_items_inserted += 1;
                    paragraphs_inserted += 1;
                    let indent_twips = 360usize * ((level as usize) + 1);
                    let mut ppr = format!(r#"<w:pPr><w:ind w:left="{indent_twips}"/></w:pPr>"#);
                    if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        ppr = inject_ppr_revision_marker(
                            &ppr,
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        );
                    }
                    let glyph = if checked { "☑" } else { "☐" };
                    let full_text = if text.is_empty() {
                        glyph.to_string()
                    } else {
                        format!("{glyph} {text}")
                    };
                    let runs = compile_md_inline_to_ooxml(
                        &full_text,
                        base_run_style,
                        tb.as_mut(),
                        link_collector.as_mut(),
                        use_footnotes.then_some(&mut footnote_collector),
                        image_ctx.as_mut(),
                    )?;
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
                MdBlock::Table { alignments, rows } => {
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
                                base_run_style,
                                tb.as_mut(),
                                link_collector.as_mut(),
                                use_footnotes.then_some(&mut footnote_collector),
                                image_ctx.as_mut(),
                            )?;
                            let align = alignments
                                .get(c_idx)
                                .copied()
                                .unwrap_or(TableColAlign::Default);
                            let jc_xml = match align {
                                TableColAlign::Left => r#"<w:pPr><w:jc w:val="left"/></w:pPr>"#,
                                TableColAlign::Center => r#"<w:pPr><w:jc w:val="center"/></w:pPr>"#,
                                TableColAlign::Right => r#"<w:pPr><w:jc w:val="right"/></w:pPr>"#,
                                TableColAlign::Default => "",
                            };
                            let ppr = if let Some(ref mut t) = tb {
                                let pid = t.alloc_id();
                                let base_cell_ppr = if jc_xml.is_empty() {
                                    "<w:pPr/>"
                                } else {
                                    jc_xml
                                };
                                inject_ppr_revision_marker(
                                    base_cell_ppr,
                                    "ins",
                                    pid,
                                    &opts.base.author,
                                    &date_iso,
                                )
                            } else {
                                jc_xml.to_string()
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
                    let mut ppr = format!(
                        r#"<w:pPr>{quote_style_attr}<w:pBdr><w:left w:val="single" w:sz="18" w:space="12" w:color="888888"/></w:pBdr><w:ind w:left="{indent_twips}"/></w:pPr>"#
                    );
                    if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        ppr = inject_ppr_revision_marker(
                            &ppr,
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        );
                    }
                    let runs = compile_md_inline_to_ooxml(
                        &text,
                        base_run_style,
                        tb.as_mut(),
                        link_collector.as_mut(),
                        use_footnotes.then_some(&mut footnote_collector),
                        image_ctx.as_mut(),
                    )?;
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
                MdBlock::Callout { kind, text } => {
                    callouts_inserted += 1;
                    paragraphs_inserted += 1;
                    let (border_color, fill_color, tag_label) = kind.style_tokens();
                    let mut ppr = format!(
                        r#"<w:pPr>{quote_style_attr}<w:pBdr><w:left w:val="single" w:sz="24" w:space="12" w:color="{border_color}"/></w:pBdr><w:shd w:val="clear" w:color="auto" w:fill="{fill_color}"/><w:spacing w:before="100" w:after="100"/><w:ind w:left="720"/></w:pPr>"#
                    );
                    if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        ppr = inject_ppr_revision_marker(
                            &ppr,
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        );
                    }
                    let header_run = RunBuilder::from_style(tag_label, base_run_style)
                        .bold(true)
                        .color(border_color)
                        .build_xml();
                    let mut runs = match tb.as_mut() {
                        Some(t) => t.wrap_insertion(&header_run)?,
                        None => header_run,
                    };
                    if !text.trim().is_empty() {
                        let br_run = "<w:r><w:br/></w:r>";
                        match tb.as_mut() {
                            Some(t) => runs.push_str(&t.wrap_insertion(br_run)?),
                            None => runs.push_str(br_run),
                        }
                        let body_runs = compile_md_inline_to_ooxml(
                            &text,
                            base_run_style,
                            tb.as_mut(),
                            link_collector.as_mut(),
                            use_footnotes.then_some(&mut footnote_collector),
                            image_ctx.as_mut(),
                        )?;
                        runs.push_str(&body_runs);
                    }
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
                MdBlock::HorizontalRule => {
                    paragraphs_inserted += 1;
                    let mut ppr = r#"<w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="auto"/></w:pBdr></w:pPr>"#.to_string();
                    if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        ppr = inject_ppr_revision_marker(
                            &ppr,
                            "ins",
                            pid,
                            &opts.base.author,
                            &date_iso,
                        );
                    }
                    xml_out.push_str(&format!("<w:p>{ppr}</w:p>"));
                }
                MdBlock::Paragraph { text } => {
                    paragraphs_inserted += 1;
                    if let Some(ref mut img_ctx) = image_ctx {
                        let pieces = parse_md_inline(&text);
                        if let Some((alt, url)) = standalone_local_image(&pieces) {
                            let alt_trimmed = alt.trim();
                            let url_trimmed = url.trim();
                            if let Some(drawing_xml) = img_ctx.embed_image_drawing(
                                alt_trimmed,
                                url_trimmed,
                                link_collector.as_mut(),
                            )? {
                                let base_fig_ppr = r#"<w:pPr><w:jc w:val="center"/></w:pPr>"#;
                                let ppr = if let Some(ref mut t) = tb {
                                    let pid = t.alloc_id();
                                    inject_ppr_revision_marker(
                                        base_fig_ppr,
                                        "ins",
                                        pid,
                                        &opts.base.author,
                                        &date_iso,
                                    )
                                } else {
                                    base_fig_ppr.to_string()
                                };
                                let run_xml = format!("<w:r>{drawing_xml}</w:r>");
                                let runs = match tb.as_mut() {
                                    Some(t) => t.wrap_insertion(&run_xml)?,
                                    None => run_xml,
                                };
                                xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                                continue;
                            }
                            let ppr = if let Some(ref mut t) = tb {
                                let pid = t.alloc_id();
                                let base = if base_ppr.is_empty() {
                                    "<w:pPr/>"
                                } else {
                                    base_ppr
                                };
                                inject_ppr_revision_marker(
                                    base,
                                    "ins",
                                    pid,
                                    &opts.base.author,
                                    &date_iso,
                                )
                            } else {
                                base_ppr.to_string()
                            };
                            let run_xml = format_image_placeholder_run(
                                alt_trimmed,
                                url_trimmed,
                                base_run_style,
                            );
                            let runs = match tb.as_mut() {
                                Some(t) => t.wrap_insertion(&run_xml)?,
                                None => run_xml,
                            };
                            xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                            continue;
                        }
                    }
                    let ppr = if let Some(ref mut t) = tb {
                        let pid = t.alloc_id();
                        let base = if base_ppr.is_empty() {
                            "<w:pPr/>"
                        } else {
                            base_ppr
                        };
                        inject_ppr_revision_marker(base, "ins", pid, &opts.base.author, &date_iso)
                    } else {
                        base_ppr.to_string()
                    };
                    let runs = compile_md_inline_to_ooxml(
                        &text,
                        base_run_style,
                        tb.as_mut(),
                        link_collector.as_mut(),
                        use_footnotes.then_some(&mut footnote_collector),
                        image_ctx.as_mut(),
                    )?;
                    xml_out.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
                }
            }
        }

        match image_ctx {
            Some(ctx) => (
                ctx.new_media,
                ctx.images_embedded,
                ctx.images_skipped,
                ctx.image_warnings,
            ),
            None => (Vec::new(), 0, 0, Vec::new()),
        }
    };

    let footnotes_inserted = footnote_collector.ordered_notes.len();
    let updated_footnotes = build_footnotes_xml_from_notes(
        footnotes_xml,
        &footnote_collector.ordered_notes,
        base_run_style,
    )?;
    if !new_rels.is_empty()
        && let Some(rels) = cur_rels.take()
    {
        cur_rels = Some(crate::comments::insert_before_closing_or_expand(
            &rels,
            "</Relationships>",
            "<Relationships",
            &new_rels.concat(),
            "word/_rels/document.xml.rels",
        )?);
    }

    if updated_footnotes.is_some() {
        if let Some(ct) = cur_ct.take() {
            let (next_ct, _) = ensure_notes_in_content_types(&ct, NoteKind::Footnote)?;
            cur_ct = Some(next_ct);
        }
        if let Some(rels) = cur_rels.take() {
            let (next_rels, _) = ensure_notes_in_rels(&rels, NoteKind::Footnote)?;
            cur_rels = Some(next_rels);
        }
    }

    Ok(CompiledBlocksOutput {
        xml_out,
        updated_num: cur_num,
        updated_footnotes,
        updated_ct: cur_ct,
        updated_rels: cur_rels,
        new_media,
        report: AppendMarkdownExtReport {
            base: AppendMarkdownReport {
                paragraphs_inserted,
                headings_inserted,
                lists_inserted,
                tables_inserted,
                math_blocks_inserted,
                track_changes: opts.base.track_changes,
                numbering_created,
            },
            footnotes_inserted,
            callouts_inserted,
            task_items_inserted,
            images_embedded,
            images_skipped,
            image_warnings,
            frontmatter,
        },
    })
}

fn tc_needs_trailing_para(doc_xml: &str, insert_offset: usize) -> bool {
    let mut reader = Reader::from_str(doc_xml);
    let mut tc_depths: Vec<usize> = Vec::new();
    let mut depth = 0usize;
    let mut target_tc_depth: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return false,
            Ok(ev) => ev,
        };
        if ev_start >= insert_offset && target_tc_depth.is_none() {
            let Some(d) = tc_depths.last().copied() else {
                return false;
            };
            target_tc_depth = Some(d);
        }
        match ev {
            Event::Start(ref e) => {
                depth += 1;
                if let Some(target_d) = target_tc_depth
                    && depth == target_d + 1
                    && e.name().as_ref() == "w:p"
                {
                    return false;
                }
                if e.name().as_ref() == "w:tc" {
                    tc_depths.push(depth);
                }
            }
            Event::Empty(ref e) => {
                if let Some(target_d) = target_tc_depth
                    && depth == target_d
                    && e.name().as_ref() == "w:p"
                {
                    return false;
                }
            }
            Event::End(ref e) => {
                if let Some(target_d) = target_tc_depth
                    && depth == target_d
                    && e.name().as_ref() == "w:tc"
                {
                    return true;
                }
                if e.name().as_ref() == "w:tc" {
                    tc_depths.pop();
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
}

struct AppendMarkdownCoreOutput {
    updated_doc: String,
    updated_num: Option<String>,
    updated_footnotes: Option<String>,
    updated_ct: Option<String>,
    updated_rels: Option<String>,
    new_media: Vec<(String, Vec<u8>)>,
    report: AppendMarkdownExtReport,
}

#[allow(clippy::too_many_arguments)]
fn append_markdown_core_ext(
    doc_xml: &str,
    styles_xml: Option<&str>,
    numbering_xml: Option<&str>,
    footnotes_xml: Option<&str>,
    ct_xml: Option<&str>,
    rels_xml: Option<&str>,
    markdown: &str,
    image_resolver: Option<MarkdownImageResolverInput<'_>>,
    opts: &AppendMarkdownExtOptions,
) -> Result<AppendMarkdownCoreOutput, ReviewError> {
    let idx = DocumentIndex::parse(doc_xml)?;
    let (insert_offset, target_para_idx, after_in_table, base_run_style, base_ppr) =
        if let Some(ref sel_str) = opts.base.after {
            let sel = parse_flex_para_selector(sel_str)?;
            let p = resolve_paragraph(&idx, &sel)?;
            if p.in_textbox {
                return Err(ReviewError::Edit(format!(
                    "cannot append markdown after textbox paragraph p{}",
                    p.index
                )));
            }
            let tpl = extract_para_style_template(p.span.slice(doc_xml));
            let base_ppr = crate::edit::strip_inserted_para_layout_props(&tpl.p_pr_xml);
            (
                p.span.end,
                Some(p.index),
                p.in_table,
                tpl.run_style,
                base_ppr,
            )
        } else {
            let slots = find_body_section_slots(doc_xml)?;
            let pos = if let Some(trailing) = slots.last().filter(|s| s.is_body_trailing) {
                trailing.span.start
            } else {
                let (_, body_close) = find_body_bounds(doc_xml).ok_or_else(|| {
                    ReviewError::Xml(
                        "missing <w:body>...</w:body> in word/document.xml".to_string(),
                    )
                })?;
                body_close
            };
            let tpl = idx
                .paragraphs
                .last()
                .map(|p| extract_para_style_template(p.span.slice(doc_xml)))
                .unwrap_or_default();
            let base_ppr = crate::edit::strip_inserted_para_layout_props(&tpl.p_pr_xml);
            (pos, None, false, tpl.run_style, base_ppr)
        };

    let max_width_emu = section_textwidth_emu(doc_xml, target_para_idx);
    let max_doc_fn_id = max_footnote_id_in_xml(doc_xml, "w:footnoteReference");
    let compiled = compile_markdown_blocks(
        markdown,
        styles_xml,
        numbering_xml,
        footnotes_xml,
        ct_xml,
        rels_xml,
        &base_run_style,
        &base_ppr,
        max_doc_fn_id,
        idx.revision_stats.max_id,
        max_width_emu,
        image_resolver,
        opts,
    )?;

    if compiled.xml_out.is_empty() {
        return Ok(AppendMarkdownCoreOutput {
            updated_doc: doc_xml.to_string(),
            updated_num: None,
            updated_footnotes: None,
            updated_ct: None,
            updated_rels: None,
            new_media: Vec::new(),
            report: compiled.report,
        });
    }

    let mut xml_out = compiled.xml_out;
    if after_in_table
        && xml_out.ends_with("</w:tbl>")
        && tc_needs_trailing_para(doc_xml, insert_offset)
    {
        xml_out.push_str("<w:p/>");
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

    let delta = target_doc.len().saturating_sub(doc_xml.len());
    let replace_span = if opts.no_trailing_empty_para && opts.base.after.is_none() {
        idx.paragraphs
            .last()
            .filter(|p| !p.in_table)
            .filter(|last_p| {
                last_p.span.end <= insert_offset
                    && doc_xml[last_p.span.end..insert_offset].trim().is_empty()
                    && is_empty_placeholder_para(last_p.span.slice(doc_xml))
            })
            .map(|last_p| ByteSpan {
                start: last_p.span.start + delta,
                end: last_p.span.end + delta,
            })
    } else {
        None
    };

    let mut patches = PatchSet::new();
    if let Some(span) = replace_span {
        patches.replace(span, xml_out);
    } else {
        patches.insert_at(adj_offset, xml_out);
    }

    let updated_doc = patches.apply(&target_doc)?;
    verify_well_formed_xml(&updated_doc)?;

    Ok(AppendMarkdownCoreOutput {
        updated_doc,
        updated_num: compiled.updated_num,
        updated_footnotes: compiled.updated_footnotes,
        updated_ct: compiled.updated_ct,
        updated_rels: compiled.updated_rels,
        new_media: compiled.new_media,
        report: compiled.report,
    })
}

/// Extended Markdown -> `.docx` package insertion: supports YAML frontmatter propagation
/// to `docProps/core.xml`, footnotes (`word/footnotes.xml`), GFM task lists, callout blocks,
/// table column alignments, Headings 1–6, fenced code blocks (`Code` style), and
/// `no_trailing_empty_para` for clean `--from-md` scaffolding.
///
/// Performs zero disk I/O: local Markdown images are rendered as italic text placeholders.
/// To embed local images via a caller-controlled resolver, use
/// [`append_markdown_to_pkg_ext_with_image_resolver`].
pub fn append_markdown_to_pkg_ext<B: MergePackageWrite>(
    pkg: &mut B,
    markdown: &str,
    opts: &AppendMarkdownExtOptions,
) -> Result<AppendMarkdownExtReport, ReviewError> {
    append_markdown_to_pkg_ext_impl(pkg, markdown, opts, None)
}

/// Like [`append_markdown_to_pkg_ext`], but accepts a caller-injected image resolver for local
/// Markdown images (`![alt](path)`), enforcing `image_limits` and embedding valid PNG, JPEG,
/// and SVG images as DrawingML figures while keeping `wordx-review` free of direct disk I/O.
pub fn append_markdown_to_pkg_ext_with_image_resolver<B, F>(
    pkg: &mut B,
    markdown: &str,
    opts: &AppendMarkdownExtOptions,
    image_limits: MarkdownImageLimits,
    mut resolver: F,
) -> Result<AppendMarkdownExtReport, ReviewError>
where
    B: MergePackageWrite,
    F: FnMut(&str) -> Result<MarkdownImageResolution, ReviewError>,
{
    append_markdown_to_pkg_ext_impl(pkg, markdown, opts, Some((&mut resolver, image_limits)))
}

fn append_markdown_to_pkg_ext_impl<B: MergePackageWrite>(
    pkg: &mut B,
    markdown: &str,
    opts: &AppendMarkdownExtOptions,
    image_resolver: Option<(MarkdownImageResolverFn<'_>, MarkdownImageLimits)>,
) -> Result<AppendMarkdownExtReport, ReviewError> {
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
    let footnotes_xml = if pkg.has_part("word/footnotes.xml") {
        Some(pkg.read_part_string("word/footnotes.xml")?)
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

    let resolver_input = if let Some((resolver, limits)) = image_resolver {
        let existing_entries = pkg.part_names();
        let mut extra_xml_parts = Vec::new();
        for part_name in &existing_entries {
            let is_drawing_part = ((part_name.starts_with("word/header")
                || part_name.starts_with("word/footer"))
                && part_name.ends_with(".xml"))
                || matches!(
                    part_name.as_str(),
                    "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
                );
            if is_drawing_part && let Ok(xml) = pkg.read_part_string(part_name) {
                extra_xml_parts.push(xml);
            }
        }
        let mut part_refs = Vec::with_capacity(1 + extra_xml_parts.len());
        part_refs.push(doc_xml.as_str());
        for xml in &extra_xml_parts {
            part_refs.push(xml.as_str());
        }
        let next_doc_pr_id = next_doc_pr_id_across_parts(&part_refs);
        let used_names = collect_drawing_names(&part_refs);
        Some(MarkdownImageResolverInput {
            resolver,
            limits,
            existing_entries,
            used_names,
            next_doc_pr_id,
        })
    } else {
        None
    };

    let out = append_markdown_core_ext(
        &doc_xml,
        styles_xml.as_deref(),
        numbering_xml.as_deref(),
        footnotes_xml.as_deref(),
        ct_xml.as_deref(),
        rels_xml.as_deref(),
        markdown,
        resolver_input,
        opts,
    )?;

    if out.updated_doc != doc_xml {
        pkg.set_part_string("word/document.xml", &out.updated_doc);
    }
    if let Some(nxml) = out.updated_num {
        pkg.set_part_string("word/numbering.xml", &nxml);
    }
    if let Some(fxml) = out.updated_footnotes {
        pkg.set_part_string("word/footnotes.xml", &fxml);
    }
    if let Some(ct) = out.updated_ct {
        pkg.set_part_string("[Content_Types].xml", &ct);
    }
    if let Some(rels) = out.updated_rels {
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
    }
    for (media_path, bytes) in out.new_media {
        pkg.set_part_bytes(&media_path, bytes);
    }
    let rep = out.report;

    if opts.apply_frontmatter_to_core
        && let Some(ref fm) = rep.frontmatter
    {
        let has_core_fields = fm.title.is_some()
            || fm.author.is_some()
            || fm.subject.is_some()
            || fm.description.is_some()
            || fm.keywords.is_some();
        if has_core_fields {
            if pkg.has_part("docProps/core.xml") {
                let core_xml = pkg.read_part_string("docProps/core.xml")?;
                let updated_core = apply_parsed_frontmatter_to_core_xml(&core_xml, fm);
                if updated_core != core_xml {
                    verify_well_formed_xml(&updated_core)?;
                    pkg.set_part_string("docProps/core.xml", &updated_core);
                }
            } else {
                let base_core = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:dcmitype="http://purl.org/dc/dcmitype/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <cp:revision>1</cp:revision>
</cp:coreProperties>"#;
                let updated_core = apply_parsed_frontmatter_to_core_xml(base_core, fm);
                verify_well_formed_xml(&updated_core)?;
                pkg.set_part_string("docProps/core.xml", &updated_core);
                if pkg.has_part("[Content_Types].xml") {
                    let ct = pkg.read_part_string("[Content_Types].xml")?;
                    let (updated_ct, changed) = crate::meta::ensure_override_in_ct(
                        &ct,
                        "/docProps/core.xml",
                        "application/vnd.openxmlformats-package.core-properties+xml",
                    )?;
                    if changed {
                        pkg.set_part_string("[Content_Types].xml", &updated_ct);
                    }
                }
                if pkg.has_part("_rels/.rels") {
                    let rels = pkg.read_part_string("_rels/.rels")?;
                    let (updated_rels, changed) = crate::meta::ensure_rel_in_rels(
                        &rels,
                        "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties",
                        "docProps/core.xml",
                    )?;
                    if changed {
                        pkg.set_part_string("_rels/.rels", &updated_rels);
                    }
                }
            }
        }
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

    fn export_md_for_test<P: MergePackageRead>(
        pkg: &P,
        opts: &ExportMarkdownOptions,
    ) -> Result<ExportMarkdownResult, ReviewError> {
        let ext = ExportMarkdownExtOptions {
            base: opts.clone(),
            include_comments: false,
            para_range: None,
        };
        export_markdown_with_ext_opts(pkg, &ext, &mut |_rel, _bytes| Ok(()))
    }

    fn append_md_doc_for_test(
        doc_xml: &str,
        markdown: &str,
        opts: &AppendMarkdownOptions,
    ) -> Result<(String, AppendMarkdownReport), ReviewError> {
        let ext = AppendMarkdownExtOptions {
            base: opts.clone(),
            no_trailing_empty_para: false,
            apply_frontmatter_to_core: false,
        };
        let out =
            append_markdown_core_ext(doc_xml, None, None, None, None, None, markdown, None, &ext)?;
        Ok((out.updated_doc, out.report.base))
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

        let app_rep = append_markdown_to_pkg_ext(
            &mut pkg,
            md_snippet,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions {
                    after: Some("p1".to_string()),
                    track_changes: true,
                    author: "Reviewer".to_string(),
                    date_iso: Some("2026-12-01T00:00:00Z".to_string()),
                },
                no_trailing_empty_para: false,
                apply_frontmatter_to_core: false,
            },
        )
        .unwrap()
        .base;
        assert_eq!(app_rep.headings_inserted, 1);
        assert_eq!(app_rep.lists_inserted, 3);
        assert_eq!(app_rep.tables_inserted, 1);
        assert_eq!(app_rep.math_blocks_inserted, 1);
        assert!(app_rep.numbering_created);

        let exported_final = export_md_for_test(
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

        let exported_markup = export_md_for_test(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Markup,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        assert!(exported_markup.markdown.contains("++"));

        let exported_orig = export_md_for_test(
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

        let mut streamed: Vec<(String, Vec<u8>)> = Vec::new();
        let res = export_markdown_with_ext_opts(
            &pkg,
            &ExportMarkdownExtOptions {
                base: ExportMarkdownOptions {
                    view: MarkdownView::Markup,
                    frontmatter: false,
                    extract_media_prefix: Some("assets".to_string()),
                },
                include_comments: false,
                para_range: None,
            },
            &mut |rel_path, bytes| {
                streamed.push((rel_path.to_string(), bytes.to_vec()));
                Ok(())
            },
        )
        .unwrap();
        assert!(res.markdown.contains("~~old~~"));
        assert!(res.markdown.contains("++new++"));
        assert!(res.markdown.contains("[^1]"));
        assert!(res.markdown.contains("[^1]: Note text."));
        assert!(res.markdown.contains("![Trend plot](assets/chart1.png)"));
        assert_eq!(res.footnotes_exported, 1);
        assert_eq!(streamed.len(), 1);
        assert_eq!(streamed[0].0, "assets/chart1.png");
        assert_eq!(streamed[0].1, vec![0x89, b'P', b'N', b'G']);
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

        let opts = ExportMarkdownExtOptions {
            base: ExportMarkdownOptions {
                view: MarkdownView::Final,
                frontmatter: false,
                extract_media_prefix: Some("assets/".to_string()),
            },
            include_comments: false,
            para_range: None,
        };

        let mut streamed: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut sink_calls = 0usize;
        let streamed_res = export_markdown_with_ext_opts(&pkg, &opts, &mut |rel_path, bytes| {
            sink_calls += 1;
            streamed.insert(rel_path.to_string(), bytes.to_vec());
            Ok(())
        })
        .unwrap();

        assert_eq!(streamed_res.paragraphs_exported, 3);
        assert!(
            streamed_res
                .markdown
                .contains("![First figure](assets/chart1.png)")
        );
        assert!(
            streamed_res
                .markdown
                .contains("![Second figure](assets/diagram2.jpg)")
        );
        assert!(
            streamed_res
                .markdown
                .contains("![Duplicate figure](assets/chart1.png)")
        );
        assert_eq!(sink_calls, 2);
        assert_eq!(streamed.len(), 2);
        assert_eq!(streamed.get("assets/chart1.png"), Some(&chart_bytes));
        assert_eq!(streamed.get("assets/diagram2.jpg"), Some(&diagram_bytes));
        assert!(!streamed.contains_key("assets/unused.png"));

        let err = export_markdown_with_ext_opts(&pkg, &opts, &mut |_rel_path, _bytes| {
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

        let rep = append_markdown_to_pkg_ext(
            &mut pkg,
            md,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions {
                    after: None,
                    track_changes: false,
                    author: "Tester".to_string(),
                    date_iso: None,
                },
                no_trailing_empty_para: false,
                apply_frontmatter_to_core: false,
            },
        )
        .unwrap()
        .base;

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
        let exported = export_md_for_test(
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

        // Single-XML append helper must also render ![alt](...) safely with zero disk I/O
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Base</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let (out_doc, _) = append_md_doc_for_test(
            doc,
            "![Missing](nonexistent/secret.png)",
            &AppendMarkdownOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&out_doc).unwrap();
        assert!(out_doc.contains("[Image: Missing (nonexistent/secret.png)]"));
        assert!(!out_doc.contains('!'));
    }

    #[test]
    fn yaml_frontmatter_footnotes_tasks_callouts_alignments_styles_and_roundtrip() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p/><w:sectPr/></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading4"><w:name w:val="heading 4"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading5"><w:name w:val="heading 5"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading6"><w:name w:val="heading 6"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Quote"><w:name w:val="Quote"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Code"><w:name w:val="Code"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let core = r#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"><dc:title></dc:title><dc:creator></dc:creator></cp:coreProperties>"#;

        let mut pkg = MemPkg::new()
            .with_str("[Content_Types].xml", ct)
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels)
            .with_str("word/styles.xml", styles)
            .with_str("docProps/core.xml", core);

        let md = concat!(
            "---\n",
            "title: \"Synthetic Paper\"\n",
            "author:\n",
            "  - Alice\n",
            "  - Bob\n",
            "subject: \"Climate\"\n",
            "description: \"Short summary\"\n",
            "keywords: [radiation, dynamics]\n",
            "---\n\n",
            "# Section One\n\n",
            "#### Subheading Four\n\n",
            "##### Subheading Five\n\n",
            "###### Subheading Six\n\n",
            "Main claim[^first] and second[^2] with unresolved[^missing].\n\n",
            "[^first]: First *author* footnote.\n",
            "[^2]: Second footnote.\n\n",
            "- [ ] Open task\n",
            "  - [x] Nested **done** task\n\n",
            "> [!NOTE]\n",
            "> Callout body text.\n\n",
            "> [!WARNING]\n",
            "> Check convergence.\n\n",
            "> Regular quote line.\n\n",
            "```rust\n",
            "fn solve(x: f64) -> f64 { x * 2.0 }\n",
            "```\n\n",
            "| ColL | ColC | ColR |\n",
            "| :--- | :---: | ---: |\n",
            "| Left | Center | Right |\n",
        );

        let rep = append_markdown_to_pkg_ext(
            &mut pkg,
            md,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions::default(),
                no_trailing_empty_para: true,
                apply_frontmatter_to_core: true,
            },
        )
        .unwrap();

        assert_eq!(rep.base.headings_inserted, 4);
        assert_eq!(rep.base.tables_inserted, 1);
        assert_eq!(rep.footnotes_inserted, 2);
        assert_eq!(rep.callouts_inserted, 2);
        assert_eq!(rep.task_items_inserted, 2);
        let fm = rep.frontmatter.as_ref().unwrap();
        assert_eq!(fm.title.as_deref(), Some("Synthetic Paper"));
        assert_eq!(fm.author.as_deref(), Some("Alice, Bob"));
        assert_eq!(fm.keywords.as_deref(), Some("radiation, dynamics"));

        let core_after = pkg.read_part_string("docProps/core.xml").unwrap();
        assert!(core_after.contains("<dc:title>Synthetic Paper</dc:title>"));
        assert!(core_after.contains("<dc:creator>Alice, Bob</dc:creator>"));
        assert!(core_after.contains("<dc:subject>Climate</dc:subject>"));
        assert!(core_after.contains("<dc:description>Short summary</dc:description>"));
        assert!(core_after.contains("<cp:keywords>radiation, dynamics</cp:keywords>"));

        let doc_after = pkg.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&doc_after).unwrap();
        // Blank scaffold <w:p/> replaced cleanly without trailing or leading empty paragraph
        assert!(!doc_after.contains("<w:p/>"));
        // Frontmatter was NOT emitted as <w:pBdr><w:bottom/> horizontal rule
        assert!(!doc_after.contains("<w:pBdr><w:bottom"));
        assert!(doc_after.contains(r#"<w:pStyle w:val="Heading4"/>"#));
        assert!(doc_after.contains(r#"<w:pStyle w:val="Heading5"/>"#));
        assert!(doc_after.contains(r#"<w:pStyle w:val="Heading6"/>"#));
        assert!(doc_after.contains(r#"<w:pStyle w:val="Quote"/>"#));
        assert!(doc_after.contains(r#"<w:pStyle w:val="Code"/>"#));
        assert!(doc_after.contains(r#"<w:footnoteReference w:id="1"/>"#));
        assert!(doc_after.contains(r#"<w:footnoteReference w:id="2"/>"#));
        assert!(doc_after.contains("[^missing]"));
        assert!(doc_after.contains("☐ Open task"));
        assert!(doc_after.contains("☑ "));
        assert!(doc_after.contains(r#"w:fill="EDF4FC""#));
        assert!(doc_after.contains(r#"w:fill="FDF6E3""#));
        assert!(doc_after.contains(r#"<w:jc w:val="left"/>"#));
        assert!(doc_after.contains(r#"<w:jc w:val="center"/>"#));
        assert!(doc_after.contains(r#"<w:jc w:val="right"/>"#));

        assert!(pkg.has_part("word/footnotes.xml"));
        let fn_xml = pkg.read_part_string("word/footnotes.xml").unwrap();
        verify_well_formed_xml(&fn_xml).unwrap();
        assert!(fn_xml.contains("First "));
        assert!(fn_xml.contains("Second footnote."));
        assert!(
            pkg.read_part_string("[Content_Types].xml")
                .unwrap()
                .contains("/word/footnotes.xml")
        );
        assert!(
            pkg.read_part_string("word/_rels/document.xml.rels")
                .unwrap()
                .contains("footnotes.xml")
        );

        // Round-trip export preserves headings 4-6, task lists, callouts, quotes, code, table alignments, footnotes
        let exported = export_markdown_with_ext_opts(
            &pkg,
            &ExportMarkdownExtOptions {
                base: ExportMarkdownOptions {
                    view: MarkdownView::Final,
                    frontmatter: true,
                    extract_media_prefix: None,
                },
                include_comments: false,
                para_range: None,
            },
            &mut |_rel, _bytes| Ok(()),
        )
        .unwrap();

        assert!(exported.markdown.contains("title: \"Synthetic Paper\""));
        assert!(exported.markdown.contains("#### Subheading Four"));
        assert!(exported.markdown.contains("##### Subheading Five"));
        assert!(exported.markdown.contains("###### Subheading Six"));
        assert!(exported.markdown.contains("- [ ] Open task"));
        assert!(exported.markdown.contains("  - [x] Nested **done** task"));
        assert!(
            exported
                .markdown
                .contains("> [!NOTE]\n> Callout body text.")
        );
        assert!(
            exported
                .markdown
                .contains("> [!WARNING]\n> Check convergence.")
        );
        assert!(exported.markdown.contains("> Regular quote line."));
        assert!(
            exported
                .markdown
                .contains("```\nfn solve(x: f64) -> f64 { x * 2.0 }\n```")
        );
        assert!(exported.markdown.contains("| :--- | :---: | ---: |"));
        assert!(exported.markdown.contains("[^1]: First author footnote."));
        assert!(exported.markdown.contains("[^2]: Second footnote."));

        // Non-frontmatter HR followed by prose must NOT be misinterpreted as YAML frontmatter
        let (non_fm, rest) = parse_yaml_frontmatter("---\nPlain prose\n---\nBody");
        assert!(non_fm.is_none());
        assert!(rest.starts_with("---\nPlain prose"));

        // Internal block compiler works standalone
        let compiled = compile_markdown_blocks(
            "Title[^a]\n\n[^a]: Note A",
            Some(styles),
            None,
            None,
            None,
            Some(rels),
            &RunStyle::default(),
            "",
            0,
            0,
            5_943_600,
            None,
            &AppendMarkdownExtOptions::default(),
        )
        .unwrap();
        assert!(compiled.updated_footnotes.is_some());
        assert_eq!(compiled.report.footnotes_inserted, 1);
    }

    #[test]
    fn rich_export_comments_blockquotes_code_rich_table_and_para_range() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:body>"#,
            // p0: Heading 1 (outside section range)
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Intro</w:t></w:r></w:p>"#,
            // p1: Heading 2 (section start)
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Analysis</w:t></w:r></w:p>"#,
            // p2: Quote with inline comment reference
            r#"<w:p><w:pPr><w:pStyle w:val="BlockText"/></w:pPr><w:commentRangeStart w:id="7"/><w:r><w:t>Quoted claim</w:t></w:r><w:commentRangeEnd w:id="7"/><w:r><w:commentReference w:id="7"/></w:r></w:p>"#,
            // p3, p4: Code block lines using monospace style
            r#"<w:p><w:pPr><w:pStyle w:val="Code"/></w:pPr><w:r><w:t>let a = 1;</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Code"/></w:pPr><w:r><w:t>let b = 2 * a;</w:t></w:r></w:p>"#,
            // Table containing p5..p8 with bold, code, OMML math, hyperlink, and Track Changes
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:pPr><w:jc w:val="left"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Term</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:pPr><w:jc w:val="right"/></w:pPr><w:r><w:t>Formula</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:rPr><w:i/></w:rPr><w:t>flux</w:t></w:r><w:r><w:t xml:space="preserve"> </w:t></w:r><w:hyperlink r:id="rId1"><w:r><w:t>ref</w:t></w:r></w:hyperlink></w:p></w:tc>"#,
            r#"<w:tc><w:p><m:oMath><m:sSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath><w:r><w:t xml:space="preserve"> </w:t></w:r><w:del w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>old</w:delText></w:r></w:del><w:ins w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>new</w:t></w:r></w:ins></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
            // p9: Trailing section heading outside range
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Appendix</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="BlockText"><w:name w:val="Block Text"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Code"><w:name w:val="Code"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/spec" TargetMode="External"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fig.png"/></Relationships>"#;
        let comments = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:comment w:id="7" w:author="ReviewerA" w:date="2026-02-01T00:00:00Z"><w:p><w:r><w:t>Verify unit</w:t></w:r></w:p></w:comment>"#,
            r#"<w:comment w:id="8" w:author="ReviewerB" w:date="2026-02-01T00:00:00Z"><w:p><w:r><w:t>Unanchored note</w:t></w:r></w:p></w:comment>"#,
            r#"</w:comments>"#,
        );

        let pkg = MemPkg::new()
            .with_str("word/document.xml", &doc)
            .with_str("word/styles.xml", styles)
            .with_str("word/_rels/document.xml.rels", rels)
            .with_str("word/comments.xml", comments);

        // Export scoped to p1..=p8 (Analysis section, excluding Intro p0 and Appendix p9)
        let mut streamed_count = 0usize;
        let res = export_markdown_with_ext_opts(
            &pkg,
            &ExportMarkdownExtOptions {
                base: ExportMarkdownOptions {
                    view: MarkdownView::Markup,
                    frontmatter: false,
                    extract_media_prefix: Some("media".to_string()),
                },
                include_comments: true,
                para_range: Some((1, 8)),
            },
            &mut |_rel, _bytes| {
                streamed_count += 1;
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(streamed_count, 0);
        assert!(!res.markdown.contains("# Intro"));
        assert!(!res.markdown.contains("## Appendix"));
        assert!(res.markdown.contains("## Analysis"));
        assert!(
            res.markdown
                .contains("> Quoted claim[comment #7 by ReviewerA: Verify unit]")
        );
        assert!(
            res.markdown
                .contains("```\nlet a = 1;\nlet b = 2 * a;\n```")
        );
        assert!(res.markdown.contains("| **Term** | Formula |"));
        assert!(res.markdown.contains("| :--- | ---: |"));
        assert!(
            res.markdown
                .contains("| *flux* [ref](https://example.org/spec) | $x^2$ ~~old~~++new++ |")
        );
        // Unanchored comment #8 is outside scoped para_range (1..=8), so it must not leak
        assert!(!res.markdown.contains("ReviewerB"));

        // When include_comments == false, no comments appear
        let no_comments = export_markdown_with_ext_opts(
            &pkg,
            &ExportMarkdownExtOptions {
                base: ExportMarkdownOptions {
                    view: MarkdownView::Final,
                    frontmatter: false,
                    extract_media_prefix: None,
                },
                include_comments: false,
                para_range: None,
            },
            &mut |_rel, _bytes| Ok(()),
        )
        .unwrap();
        assert!(!no_comments.markdown.contains("[comment #7"));
        assert!(no_comments.markdown.contains("$x^2$ new"));
    }

    #[test]
    fn markdown_with_hyperlink_and_footnote_produces_unique_relationship_ids() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

        let mut pkg = MemPkg::new()
            .with_str("[Content_Types].xml", ct)
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels);

        let md =
            "See [Example](https://example.com) for details[^1].\n\n[^1]: Supporting footnote.\n";
        let rep = append_markdown_to_pkg_ext(
            &mut pkg,
            md,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions::default(),
                no_trailing_empty_para: true,
                apply_frontmatter_to_core: false,
            },
        )
        .unwrap();

        assert_eq!(rep.footnotes_inserted, 1);

        let out_rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        let out_doc = pkg.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&out_rels).unwrap();
        verify_well_formed_xml(&out_doc).unwrap();

        let parsed_rels = parse_rels(&out_rels).unwrap();
        assert_eq!(parsed_rels.len(), 2);
        let unique_ids: BTreeSet<&str> = parsed_rels.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            unique_ids.len(),
            parsed_rels.len(),
            "duplicate Relationship/@Id in rels: {out_rels}"
        );

        let link_rel = parsed_rels
            .iter()
            .find(|r| r.target == "https://example.com")
            .unwrap();
        let fn_rel = parsed_rels
            .iter()
            .find(|r| r.target.ends_with("footnotes.xml"))
            .unwrap();
        assert_ne!(link_rel.id, fn_rel.id);
        assert!(out_doc.contains(&format!(r#"<w:hyperlink r:id="{}""#, link_rel.id)));
    }

    #[test]
    fn math_roundtrip_preserves_linear_slash_and_unicode_symbols() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Ratio </w:t></w:r>"#,
            r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><m:t>M∝P/q</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t xml:space="preserve"> and phase </w:t></w:r>"#,
            r#"<m:oMath><m:r><m:t>ϕ-p</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t xml:space="preserve"> for </w:t></w:r>"#,
            r#"<m:oMath><m:sSub><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub><m:r><m:t>i</m:t></m:r></m:sub></m:sSub></m:oMath>"#,
            r#"<w:r><w:t xml:space="preserve"> and </w:t></w:r>"#,
            r#"<m:oMath><m:sSup><m:e><m:r><m:t>u</m:t></m:r></m:e><m:sup><m:r><m:t xml:space="preserve"> </m:t></m:r></m:sup></m:sSup></m:oMath>"#,
            r#"</w:p>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:r><m:t>M∝P/q</m:t></m:r></m:oMath></m:oMathPara></w:p>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:r><m:t>ϕ-p</m:t></m:r></m:oMath></m:oMathPara></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><m:oMathPara><m:oMath><m:r><m:t>m/s</m:t></m:r></m:oMath></m:oMathPara></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Tail</w:t></w:r><m:oMath><m:r><m:t/></m:r></m:oMath></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

        let src_pkg = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels);

        let exported = export_md_for_test(
            &src_pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Final,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();

        assert!(exported.markdown.contains("$M∝P/q$"));
        assert!(exported.markdown.contains("$ϕ-p$"));
        assert!(exported.markdown.contains("$x_i$"));
        assert!(exported.markdown.contains("$u$"));
        assert!(!exported.markdown.contains("$u^$"));
        assert!(exported.markdown.contains("$$\nM∝P/q\n$$"));
        assert!(exported.markdown.contains("$$\nϕ-p\n$$"));
        assert!(exported.markdown.contains("| $$m/s$$ |"));
        assert!(exported.markdown.contains("Tail"));
        assert!(!exported.markdown.contains("Tail$$"));

        let blank_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/><w:sectPr/></w:body></w:document>"#;
        let mut dst_pkg = MemPkg::new()
            .with_str("word/document.xml", blank_doc)
            .with_str("word/_rels/document.xml.rels", rels);

        let rep = append_markdown_to_pkg_ext(
            &mut dst_pkg,
            &exported.markdown,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions::default(),
                no_trailing_empty_para: true,
                apply_frontmatter_to_core: false,
            },
        )
        .unwrap();
        assert_eq!(rep.base.math_blocks_inserted, 2);

        let out_doc = dst_pkg.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&out_doc).unwrap();
        assert!(out_doc.contains("<m:oMath>"));
        assert!(out_doc.contains("<m:oMathPara>"));
        assert!(out_doc.contains("<m:sSub>"));
        assert!(out_doc.contains("<m:t>M∝P/q</m:t>"));
        assert!(out_doc.contains("<m:t>m/s</m:t>"));
        assert!(out_doc.contains("<m:t>ϕ</m:t>"));
        assert!(out_doc.contains("<m:t>−</m:t>"));
        assert!(out_doc.contains("<m:t>p</m:t>"));

        let re_exported = export_md_for_test(
            &dst_pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Final,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        assert!(re_exported.markdown.contains("$M∝P/q$"));
        assert!(re_exported.markdown.contains("$x_i$"));
        assert!(re_exported.markdown.contains("$$\nM∝P/q\n$$"));
    }

    #[test]
    fn invalid_latex_math_still_errors_cleanly() {
        let blank_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/><w:sectPr/></w:body></w:document>"#;

        for bad_inline in [r"$\frac{a}{$", r"$\unknowncmd$", "$ $"] {
            let err =
                append_md_doc_for_test(blank_doc, bad_inline, &AppendMarkdownOptions::default())
                    .unwrap_err();
            assert!(
                err.to_string().contains("invalid inline math"),
                "unexpected error for '{bad_inline}': {err}"
            );
        }

        for bad_display in ["$$\n\\left( x\n$$", "$$\n\\unknowncmd\n$$"] {
            let err =
                append_md_doc_for_test(blank_doc, bad_display, &AppendMarkdownOptions::default())
                    .unwrap_err();
            assert!(
                err.to_string().contains("invalid display math"),
                "unexpected error for '{bad_display}': {err}"
            );
        }
    }

    #[test]
    fn append_markdown_strips_sectpr_ppr_change_and_heading_props_from_template() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/><w:tabs><w:tab w:val="center" w:pos="4536"/></w:tabs><w:sectPr><w:pgSz w:w="11906"/></w:sectPr><w:pPrChange w:id="21" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Anchor</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        for after in [Some("p0".to_string()), None] {
            let (out_untracked, _) = append_md_doc_for_test(
                doc,
                "Appended prose.",
                &AppendMarkdownOptions {
                    after: after.clone(),
                    track_changes: false,
                    ..AppendMarkdownOptions::default()
                },
            )
            .unwrap();
            verify_well_formed_xml(&out_untracked).unwrap();
            let idx_u = DocumentIndex::parse(&out_untracked).unwrap();
            let ins_u = idx_u.paragraphs[1].span.slice(&out_untracked);
            assert!(!ins_u.contains("<w:sectPr"), "{ins_u}");
            assert!(!ins_u.contains("<w:pPrChange"), "{ins_u}");
            assert!(!ins_u.contains("Heading1"), "{ins_u}");
            assert!(!ins_u.contains("<w:keepNext"), "{ins_u}");
            assert!(!ins_u.contains("<w:outlineLvl"), "{ins_u}");
            assert!(!ins_u.contains("<w:tabs"), "{ins_u}");

            let (out_tracked, _) = append_md_doc_for_test(
                doc,
                "Tracked prose.",
                &AppendMarkdownOptions {
                    after,
                    track_changes: true,
                    author: "Reviewer".to_string(),
                    date_iso: Some("2026-12-26T00:00:00Z".to_string()),
                },
            )
            .unwrap();
            verify_well_formed_xml(&out_tracked).unwrap();
            let idx_t = DocumentIndex::parse(&out_tracked).unwrap();
            assert!(idx_t.revision_stats.duplicate_rev_ids.is_empty());
            let ins_t = idx_t.paragraphs[1].span.slice(&out_tracked);
            assert!(!ins_t.contains("<w:sectPr"), "{ins_t}");
            assert!(!ins_t.contains("<w:pPrChange"), "{ins_t}");
            assert!(ins_t.contains("<w:ins "), "{ins_t}");
        }
    }

    #[test]
    fn export_md_ignores_ppr_change_and_rpr_change_snapshots() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:numId w:val="1"/><w:ilvl w:val="0"/></w:numPr><w:pBdr><w:left w:val="single"/></w:pBdr><w:ind w:left="720"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Plain prose</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/><w:pPrChange w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Live heading</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:jc w:val="right"/><w:pPrChange w:id="3" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:jc w:val="left"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:rPr><w:b w:val="0"/><w:rPrChange w:id="4" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:b/><w:i/><w:strike/><w:vertAlign w:val="superscript"/><w:rFonts w:ascii="Courier New"/><w:rStyle w:val="CodeChar"/></w:rPr></w:rPrChange><w:i/></w:rPr><w:t>Live italic</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style>"#,
            r#"<w:style w:type="character" w:styleId="CodeChar"><w:name w:val="Code Char"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let numbering = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/></w:lvl></w:abstractNum>"#,
            r#"<w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>"#,
            r#"</w:numbering>"#,
        );
        let pkg = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str("word/styles.xml", styles)
            .with_str("word/numbering.xml", numbering);

        let exported = export_md_for_test(
            &pkg,
            &ExportMarkdownOptions {
                view: MarkdownView::Final,
                frontmatter: false,
                extract_media_prefix: None,
            },
        )
        .unwrap();
        let md = exported.markdown;
        assert!(md.contains("Plain prose\n"), "{md}");
        assert!(!md.contains("# Plain prose"), "{md}");
        assert!(!md.contains("- Plain prose"), "{md}");
        assert!(!md.contains("> Plain prose"), "{md}");
        assert!(md.contains("## Live heading\n"), "{md}");
        assert!(md.contains("| ---: |"), "{md}");
        assert!(md.contains("*Live italic*"), "{md}");
        assert!(!md.contains("**"), "{md}");
        assert!(!md.contains("~~"), "{md}");
        assert!(!md.contains("<sup>"), "{md}");
        assert!(!md.contains('`'), "{md}");
    }

    #[test]
    fn empty_placeholder_para_and_upsert_core_prop_handle_xml_edges() {
        assert!(is_empty_placeholder_para(
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr></w:p>"#
        ));
        assert!(!is_empty_placeholder_para(
            r#"<w:p><w:r><w:t>Text</w:t></w:r></w:p>"#
        ));
        let core = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
            r#"<!-- <dc:title>fake</dc:title> -->"#,
            r#"<dc:title>Old</dc:title>"#,
            r#"<dc:description xml:lang="a>b">OldDesc</dc:description>"#,
            r#"</cp:coreProperties>"#,
        );
        let u1 = upsert_core_prop_elem(core, "dc:title", "New Title");
        let u2 = upsert_core_prop_elem(&u1, "dc:description", "NewDesc");
        verify_well_formed_xml(&u2).unwrap();
        assert!(u2.contains("<!-- <dc:title>fake</dc:title> -->"));
        assert!(u2.contains("<dc:title>New Title</dc:title>"));
        assert!(u2.contains(r#"<dc:description xml:lang="a>b">NewDesc</dc:description>"#));
    }

    fn synthetic_png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut b = Vec::with_capacity(33);
        b.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        b.extend_from_slice(&13u32.to_be_bytes());
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    fn synthetic_jpeg_bytes(width: u16, height: u16) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }

    fn synthetic_svg_bytes(width: u32, height: u32) -> Vec<u8> {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"><rect width="{width}" height="{height}"/></svg>"#
        )
        .into_bytes()
    }

    #[test]
    fn append_markdown_with_image_resolver_embeds_png_jpeg_svg_and_inline_tracked_images() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

        let mut pkg = MemPkg::new()
            .with_str("[Content_Types].xml", ct)
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels);

        let png = synthetic_png_bytes(1600, 800);
        let jpg = synthetic_jpeg_bytes(400, 200);
        let svg = synthetic_svg_bytes(300, 150);

        let md = concat!(
            "![Main Chart](assets/chart.png)\n\n",
            "![Photo](assets/photo.jpg)\n\n",
            "![Vector](assets/diagram.svg)\n\n",
            "Inline icon ![Icon](assets/chart.png) and remote ![Remote](https://example.org/fig.png).\n",
        );

        let mut resolver_calls: Vec<String> = Vec::new();
        let rep = append_markdown_to_pkg_ext_with_image_resolver(
            &mut pkg,
            md,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions {
                    after: None,
                    track_changes: true,
                    author: "Reviewer".to_string(),
                    date_iso: Some("2026-01-01T00:00:00Z".to_string()),
                },
                no_trailing_empty_para: false,
                apply_frontmatter_to_core: false,
            },
            MarkdownImageLimits::default(),
            |url| {
                resolver_calls.push(url.to_string());
                match url {
                    "assets/chart.png" => {
                        Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
                            bytes: png.clone(),
                            name: Some("chart".to_string()),
                        }))
                    }
                    "assets/photo.jpg" => {
                        Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
                            bytes: jpg.clone(),
                            name: Some("photo".to_string()),
                        }))
                    }
                    "assets/diagram.svg" => {
                        Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
                            bytes: svg.clone(),
                            name: Some("diagram".to_string()),
                        }))
                    }
                    other => Ok(MarkdownImageResolution::Skipped {
                        reason: format!("missing '{other}'"),
                    }),
                }
            },
        )
        .unwrap();

        assert_eq!(rep.images_embedded, 4);
        assert_eq!(rep.images_skipped, 0);
        assert!(rep.image_warnings.is_empty());
        // Remote HTTP(S) image must never hit the local resolver, and duplicate local URL is cached.
        assert_eq!(
            resolver_calls,
            vec!["assets/chart.png", "assets/photo.jpg", "assets/diagram.svg"]
        );

        let updated_doc = pkg.read_part_string("word/document.xml").unwrap();
        let updated_ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        let updated_rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        verify_well_formed_xml(&updated_doc).unwrap();
        verify_well_formed_xml(&updated_ct).unwrap();
        verify_well_formed_xml(&updated_rels).unwrap();

        // Media parts, content types, and relationships wired cleanly.
        assert!(pkg.has_part("word/media/image1.png"));
        assert!(pkg.has_part("word/media/image2.jpg"));
        assert!(pkg.has_part("word/media/image3.svg"));
        assert!(updated_ct.contains(r#"Extension="png""#));
        assert!(updated_ct.contains(r#"Extension="jpg""#));
        assert!(updated_ct.contains(r#"Extension="svg""#));
        assert!(updated_rels.contains(r#"Target="media/image1.png""#));
        assert!(updated_rels.contains(r#"Target="media/image2.jpg""#));
        assert!(updated_rels.contains(r#"Target="media/image3.svg""#));
        assert!(updated_rels.contains(r#"Target="https://example.org/fig.png""#));

        // Standalone figures centered; tracked insertions wrap drawings in <w:ins>.
        assert!(updated_doc.contains(r#"<w:jc w:val="center"/>"#));
        assert!(updated_doc.contains("<w:ins "));
        assert!(updated_doc.contains("<w:drawing "));
        assert!(updated_doc.contains("asvg:svgBlip"));

        // Unique <wp:docPr> IDs across all 4 drawings.
        let dupes =
            crate::sanitize::find_duplicate_docpr_ids(&[("word/document.xml", &updated_doc)])
                .unwrap();
        assert!(dupes.is_empty(), "duplicate docPr IDs found: {dupes:?}");

        // Wide PNG (1600px at 96 DPI = 15,240,000 EMU) must be clamped to section text width (9360 * 635 = 5,943,600 EMU).
        let figs = crate::figure::list_figures(&updated_doc, Some(&updated_rels)).unwrap();
        assert_eq!(figs.len(), 4);
        assert_eq!(figs[0].cx_emu, Some(5_943_600));
        assert_eq!(figs[0].cy_emu, Some(2_971_800));
    }

    #[test]
    fn append_markdown_with_image_resolver_handles_unsupported_formats_and_byte_caps() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Start</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

        let mut pkg = MemPkg::new()
            .with_str("[Content_Types].xml", ct)
            .with_str("word/document.xml", doc)
            .with_str("word/_rels/document.xml.rels", rels);

        let ok_png = synthetic_png_bytes(100, 50);
        let mut big_png = synthetic_png_bytes(100, 50);
        big_png.resize(200, 0);
        let webp_bytes = b"RIFF\x10\x00\x00\x00WEBPVP8 ".to_vec();

        let md = concat!(
            "![First OK](ok1.png)\n\n",
            "![Unsupported WebP](anim.webp)\n\n",
            "![Too Large](huge.png)\n\n",
            "![Exceeds Total](ok2.png)\n\n",
            "![Missing](missing.png)\n",
        );

        let rep = append_markdown_to_pkg_ext_with_image_resolver(
            &mut pkg,
            md,
            &AppendMarkdownExtOptions::default(),
            MarkdownImageLimits {
                max_image_bytes: 120,
                max_total_media_bytes: 50,
            },
            |url| match url {
                "ok1.png" | "ok2.png" => {
                    Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
                        bytes: ok_png.clone(),
                        name: None,
                    }))
                }
                "anim.webp" => Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
                    bytes: webp_bytes.clone(),
                    name: None,
                })),
                "huge.png" => Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
                    bytes: big_png.clone(),
                    name: None,
                })),
                other => Ok(MarkdownImageResolution::Skipped {
                    reason: format!("image '{other}': file not found"),
                }),
            },
        )
        .unwrap();

        assert_eq!(rep.images_embedded, 1);
        assert_eq!(rep.images_skipped, 4);
        assert_eq!(rep.image_warnings.len(), 4);
        assert!(
            rep.image_warnings
                .iter()
                .any(|w| w.contains("unsupported image format 'WebP'")),
            "{:?}",
            rep.image_warnings
        );
        assert!(
            rep.image_warnings
                .iter()
                .any(|w| w.contains("per-image cap")),
            "{:?}",
            rep.image_warnings
        );
        assert!(
            rep.image_warnings
                .iter()
                .any(|w| w.contains("total media cap")),
            "{:?}",
            rep.image_warnings
        );
        assert!(
            rep.image_warnings
                .iter()
                .any(|w| w.contains("file not found")),
            "{:?}",
            rep.image_warnings
        );

        let updated_doc = pkg.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&updated_doc).unwrap();
        assert!(updated_doc.contains("[Image: Unsupported WebP (anim.webp)]"));
        assert!(updated_doc.contains("[Image: Too Large (huge.png)]"));
        assert!(updated_doc.contains("[Image: Exceeds Total (ok2.png)]"));
        assert!(updated_doc.contains("[Image: Missing (missing.png)]"));
    }

    #[test]
    fn frontmatter_core_registration_expands_self_closing_roots_and_validates_image_urls() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:body></w:document>"#,
        );
        let md = "---\ntitle: Hello\n---\n\nParagraph text.\n";
        let opts = AppendMarkdownExtOptions {
            apply_frontmatter_to_core: true,
            ..AppendMarkdownExtOptions::default()
        };

        // 1. Self-closing [Content_Types].xml and _rels/.rels expand cleanly
        let mut pkg_self_closing = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str(
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
            )
            .with_str(
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#,
            );
        append_markdown_to_pkg_ext(&mut pkg_self_closing, md, &opts).unwrap();
        let ct_after = pkg_self_closing
            .read_part_string("[Content_Types].xml")
            .unwrap();
        let rels_after = pkg_self_closing.read_part_string("_rels/.rels").unwrap();
        verify_well_formed_xml(&ct_after).unwrap();
        verify_well_formed_xml(&rels_after).unwrap();
        assert!(ct_after.contains(r#"PartName="/docProps/core.xml""#));
        assert!(rels_after.contains(r#"Target="docProps/core.xml""#));

        // 2. Pre-existing Id="rIdCore" does not cause duplicate relationship IDs
        let mut pkg_collision = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str(
                "[Content_Types].xml",
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#,
            )
            .with_str(
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdCore" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
            );
        append_markdown_to_pkg_ext(&mut pkg_collision, md, &opts).unwrap();
        let rels_collision = pkg_collision.read_part_string("_rels/.rels").unwrap();
        verify_well_formed_xml(&rels_collision).unwrap();
        assert_eq!(rels_collision.matches(r#"Id="rIdCore""#).count(), 1);
        assert!(rels_collision.contains(r#"Target="docProps/core.xml""#));

        // 3. External MdInline::Image URLs enforce validate_external_hyperlink_url
        let mut pkg_bad_img = MemPkg::new()
            .with_str("word/document.xml", doc)
            .with_str(
                "word/_rels/document.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
            );
        let err = append_markdown_to_pkg_ext(
            &mut pkg_bad_img,
            "![alt](https://example.com/a\tb.png)",
            &AppendMarkdownExtOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, ReviewError::Edit(_)),
            "expected ReviewError::Edit, got {err:?}"
        );

        let err_no_rels = append_md_doc_for_test(
            doc,
            "![alt](https://example.com/a\nb.png)",
            &AppendMarkdownOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err_no_rels, ReviewError::Edit(_)),
            "expected ReviewError::Edit, got {err_no_rels:?}"
        );
    }

    #[test]
    fn external_http_images_are_not_counted_as_skipped_when_rels_missing() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:body></w:document>"#,
        );
        // Package intentionally omits `word/_rels/document.xml.rels` so `links` is `None`.
        let mut pkg = MemPkg::new().with_str("word/document.xml", doc).with_str(
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#,
        );
        let md = "See ![Remote](https://example.com/chart.png) and ![Plain](http://example.com/pic.jpg).\n";
        let report = append_markdown_to_pkg_ext_with_image_resolver(
            &mut pkg,
            md,
            &AppendMarkdownExtOptions::default(),
            MarkdownImageLimits::default(),
            |url| panic!("local image resolver must not be invoked for HTTP URL: {url}"),
        )
        .unwrap();
        assert_eq!(report.images_embedded, 0);
        assert_eq!(report.images_skipped, 0);
        assert!(
            report.image_warnings.is_empty(),
            "{:?}",
            report.image_warnings
        );

        let updated = pkg.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&updated).unwrap();
        assert!(updated.contains("[Image: Remote (https://example.com/chart.png)]"));
        assert!(updated.contains("[Image: Plain (http://example.com/pic.jpg)]"));
    }
}
