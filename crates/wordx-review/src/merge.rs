use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, PatchSet, escape_xml_attr, verify_well_formed_xml};

use crate::ReviewError;
use crate::figure::{ensure_image_content_type, next_doc_pr_id_across_parts, next_media_paths};
use crate::footnotes::{NoteKind, ensure_notes_in_content_types, ensure_notes_in_rels};
use crate::layout::{build_typed_sect_pr, find_body_bounds, find_body_section_slots};
use crate::numbering::{ensure_numbering_in_content_types, ensure_numbering_in_rels};
use crate::sanitize::{resolve_rel_target, scan_tag_attributes};

const STYLES_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml";
const STYLES_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles";
const HEADER_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml";
const FOOTER_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml";
const HEADER_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header";
const FOOTER_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer";

/// Read-only view of an OOXML `.docx` package consumed by [`merge_packages`].
/// Allows lazy on-demand part reads without materializing untouched media entries.
pub trait MergePackageRead {
    fn has_part(&self, name: &str) -> bool;
    fn part_names(&self) -> Vec<String>;
    fn read_part_string(&self, name: &str) -> Result<String, ReviewError>;
    fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError>;
}

/// Read-write target package mutated in-place by [`merge_packages`].
/// Untouched media parts on the base package are never read, preserving ZIP passthrough streaming.
pub trait MergePackageWrite: MergePackageRead {
    fn set_part_string(&mut self, name: &str, content: &str);
    fn set_part_bytes(&mut self, name: &str, data: Vec<u8>);
}

/// How adjacent merged documents are separated inside `<w:body>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeBreakKind {
    #[default]
    Page,
    Section,
    None,
}

impl MergeBreakKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "page" => Ok(Self::Page),
            "section" | "sect" => Ok(Self::Section),
            "none" => Ok(Self::None),
            other => Err(ReviewError::Edit(format!(
                "unknown merge break kind '{other}' (expected page|section|none)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Section => "section",
            Self::None => "none",
        }
    }
}

/// Options controlling multi-document `.docx` concatenation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeOptions {
    pub break_kind: MergeBreakKind,
    pub preserve_styles: bool,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            break_kind: MergeBreakKind::Page,
            preserve_styles: false,
        }
    }
}

/// Per-part summary reported inside [`MergeReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergedPartSummary {
    pub part_index: usize,
    pub body_elements_appended: usize,
    pub rels_remapped: usize,
    pub media_copied: usize,
    pub numbering_remapped: usize,
    pub bookmarks_remapped: usize,
    pub doc_pr_remapped: usize,
    pub styles_imported: usize,
    pub styles_remapped: usize,
    pub notes_remapped: usize,
}

/// Aggregate result returned by [`merge_packages`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeReport {
    pub parts_merged: usize,
    pub break_kind: String,
    pub preserve_styles: bool,
    pub total_rels_remapped: usize,
    pub total_media_copied: usize,
    pub total_numbering_remapped: usize,
    pub total_bookmarks_remapped: usize,
    pub total_doc_pr_remapped: usize,
    pub total_styles_imported: usize,
    pub total_styles_remapped: usize,
    pub total_notes_remapped: usize,
    pub part_summaries: Vec<MergedPartSummary>,
}

#[derive(Debug, Clone)]
pub(crate) struct RelRecord {
    pub(crate) id: String,
    pub(crate) rel_type: String,
    pub(crate) target: String,
    pub(crate) target_mode: Option<String>,
}

#[derive(Debug, Clone)]
struct StyleEntry {
    style_id: String,
    style_type: String,
    name: Option<String>,
    is_default: bool,
    refs: Vec<String>,
    raw_xml: String,
}

#[derive(Debug, Clone)]
struct NumberingAbstract {
    id: u64,
    raw_xml: String,
}

#[derive(Debug, Clone)]
struct NumberingInstance {
    id: u64,
    abstract_id: Option<u64>,
    raw_xml: String,
}

#[derive(Debug, Clone)]
struct NoteEntry {
    id: i64,
    raw_xml: String,
}

#[derive(Default)]
struct PartUsage {
    rids: BTreeSet<String>,
    num_ids: BTreeSet<u64>,
    style_ids: BTreeSet<String>,
    footnote_ids: BTreeSet<i64>,
    endnote_ids: BTreeSet<i64>,
}

#[derive(Default)]
struct RemapStats {
    bookmarks: usize,
    doc_pr: usize,
}

struct MergeState {
    existing_entries: BTreeSet<String>,
    base_ct_xml: String,
    base_rels_xml: String,
    max_rid: usize,
    base_styles_xml: Option<String>,
    base_style_ids: HashSet<String>,
    base_style_raw: HashMap<String, String>,
    base_default_style_types: HashSet<String>,
    all_style_ids: HashSet<String>,
    base_numbering_xml: Option<String>,
    max_abs_num_id: u64,
    max_num_id: u64,
    base_footnotes_xml: Option<String>,
    base_footnotes_rels_xml: Option<String>,
    base_footnotes_rels_dirty: bool,
    max_fn_rid: usize,
    max_footnote_id: i64,
    base_endnotes_xml: Option<String>,
    base_endnotes_rels_xml: Option<String>,
    base_endnotes_rels_dirty: bool,
    max_en_rid: usize,
    max_endnote_id: i64,
    max_bookmark_id: i64,
    used_bookmark_names: HashSet<String>,
    next_doc_pr_id: u64,
    max_rev_id: i64,
}

fn is_rid_attr_name(name: &str) -> bool {
    name == "o:relid"
        || (name.starts_with("r:")
            && matches!(
                name,
                "r:id" | "r:embed" | "r:link" | "r:cs" | "r:dm" | "r:lo" | "r:qs" | "r:pict"
            ))
}

pub(crate) fn is_revision_id_element(name: &str) -> bool {
    matches!(
        name,
        "w:ins"
            | "w:del"
            | "w:moveFrom"
            | "w:moveTo"
            | "w:moveFromRangeStart"
            | "w:moveFromRangeEnd"
            | "w:moveToRangeStart"
            | "w:moveToRangeEnd"
            | "w:cellIns"
            | "w:cellDel"
            | "w:cellMerge"
            | "w:rPrChange"
            | "w:pPrChange"
            | "w:sectPrChange"
            | "w:tblPrChange"
            | "w:trPrChange"
            | "w:tcPrChange"
            | "w:tblGridChange"
            | "w:numberingChange"
    )
}

fn unescape_xml_attr_raw(raw: &str) -> String {
    quick_xml::escape::unescape(raw)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| raw.to_string())
}

fn ensure_open_root(xml: &str, local_name: &str) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == local_name => {
                return Ok(xml.to_string());
            }
            Event::Empty(ref e) if e.local_name().as_ref() == local_name => {
                if ev_end >= 2 && xml.as_bytes().get(ev_end - 2..ev_end) == Some(b"/>") {
                    let qname = e.name().as_ref().to_string();
                    let mut patches = PatchSet::new();
                    patches.replace(
                        ByteSpan {
                            start: ev_end - 2,
                            end: ev_end,
                        },
                        format!("></{qname}>"),
                    );
                    return Ok(patches.apply(xml)?);
                }
                break;
            }
            _ => {}
        }
    }
    Ok(xml.to_string())
}

fn media_mime_for_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "emf" => "image/x-emf",
        "wmf" => "image/x-wmf",
        _ => "application/octet-stream",
    }
}

fn is_singleton_doc_rel(rel_type: &str, target: &str) -> bool {
    let lower_t = rel_type.to_ascii_lowercase();
    let lower_target = target.to_ascii_lowercase();
    lower_t.ends_with("/styles")
        || lower_t.ends_with("/styleswitheffects")
        || lower_t.ends_with("/settings")
        || lower_t.ends_with("/websettings")
        || lower_t.ends_with("/fonttable")
        || lower_t.ends_with("/theme")
        || lower_t.ends_with("/numbering")
        || lower_t.ends_with("/footnotes")
        || lower_t.ends_with("/endnotes")
        || lower_t.ends_with("/comments")
        || lower_t.ends_with("/commentsextended")
        || lower_t.ends_with("/commentsids")
        || lower_t.ends_with("/commentsextensible")
        || lower_t.ends_with("/people")
        || lower_t.ends_with("/glossarydocument")
        || lower_target == "styles.xml"
        || lower_target == "settings.xml"
        || lower_target == "numbering.xml"
        || lower_target == "footnotes.xml"
        || lower_target == "endnotes.xml"
}

pub(crate) fn parse_rels(rels_xml: &str) -> Result<Vec<RelRecord>, ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut out = Vec::new();
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid .rels XML: {e}")))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e)
                if e.local_name().as_ref() == "Relationship" =>
            {
                let id = wordx_span::attr_value_strict(e, "Id").unwrap_or_default();
                let rel_type = wordx_span::attr_value_strict(e, "Type").unwrap_or_default();
                let target = wordx_span::attr_value_strict(e, "Target").unwrap_or_default();
                let target_mode = wordx_span::attr_value_strict(e, "TargetMode");
                if !id.is_empty() && !target.is_empty() {
                    out.push(RelRecord {
                        id,
                        rel_type,
                        target,
                        target_mode,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn max_rid_in_rels(rels: &[RelRecord]) -> usize {
    rels.iter()
        .filter_map(|r| {
            r.id.strip_prefix("rId")
                .and_then(|s| s.parse::<usize>().ok())
        })
        .max()
        .unwrap_or(0)
}

fn append_rels_entries(rels_xml: &str, entries: &[String]) -> Result<String, ReviewError> {
    if entries.is_empty() {
        return Ok(rels_xml.to_string());
    }
    let expanded = ensure_open_root(rels_xml, "Relationships")?;
    let close_idx = expanded
        .rfind("</Relationships>")
        .ok_or_else(|| ReviewError::Xml("missing </Relationships> in .rels".to_string()))?;
    let mut patches = PatchSet::new();
    patches.insert_at(close_idx, entries.concat());
    Ok(patches.apply(&expanded)?)
}

fn ensure_ct_override(
    ct_xml: &str,
    part_path: &str,
    content_type: &str,
) -> Result<(String, bool), ReviewError> {
    let part_name = if part_path.starts_with('/') {
        part_path.to_string()
    } else {
        format!("/{part_path}")
    };
    let expanded = ensure_open_root(ct_xml, "Types")?;
    let mut reader = Reader::from_str(&expanded);
    let mut close_offset = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) if e.local_name().as_ref() == "Override" => {
                if wordx_span::attr_value_strict(e, "PartName")
                    .is_some_and(|p| p.eq_ignore_ascii_case(&part_name))
                {
                    return Ok((ct_xml.to_string(), false));
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == "Types" => {
                close_offset = Some(ev_start);
            }
            _ => {}
        }
    }
    let insert_at = close_offset
        .ok_or_else(|| ReviewError::Xml("missing </Types> in [Content_Types].xml".into()))?;
    let tag = format!(
        r#"<Override PartName="{}" ContentType="{}"/>"#,
        escape_xml_attr(&part_name),
        escape_xml_attr(content_type)
    );
    let mut patches = PatchSet::new();
    patches.insert_at(insert_at, tag);
    Ok((patches.apply(&expanded)?, true))
}

fn ensure_styles_in_rels(rels_xml: &str) -> Result<String, ReviewError> {
    let rels = parse_rels(rels_xml)?;
    if rels.iter().any(|r| r.rel_type == STYLES_REL_TYPE) {
        return Ok(rels_xml.to_string());
    }
    let next_id = max_rid_in_rels(&rels) + 1;
    let tag = format!(
        r#"<Relationship Id="rId{next_id}" Type="{STYLES_REL_TYPE}" Target="styles.xml"/>"#
    );
    append_rels_entries(rels_xml, &[tag])
}

fn allocate_unique_media(existing_entries: &mut BTreeSet<String>, ext: &str) -> (String, String) {
    let mut snapshot: Vec<String> = existing_entries.iter().cloned().collect();
    loop {
        let (full_path, rel_target) = next_media_paths(&snapshot, ext);
        if existing_entries.insert(full_path.clone()) {
            return (full_path, rel_target);
        }
        snapshot.push(full_path);
    }
}

fn is_media_rel_or_path(rel_type: &str, resolved_path: &str) -> bool {
    let lower_path = resolved_path.to_ascii_lowercase();
    if lower_path.ends_with(".xml") {
        return false;
    }
    let lower_type = rel_type.to_ascii_lowercase();
    lower_path.starts_with("word/media/")
        || lower_type.ends_with("/image")
        || lower_type.ends_with("/audio")
        || lower_type.ends_with("/video")
        || lower_type.ends_with("/media")
}

fn rels_path_for_part(part_path: &str) -> String {
    part_path
        .rsplit_once('/')
        .map(|(dir, file)| format!("{dir}/_rels/{file}.rels"))
        .unwrap_or_else(|| format!("_rels/{part_path}.rels"))
}

fn relative_rel_target(from_part: &str, to_part: &str) -> String {
    let from_segs: Vec<&str> = from_part.split('/').collect();
    let to_segs: Vec<&str> = to_part.split('/').collect();
    let from_dirs = &from_segs[..from_segs.len().saturating_sub(1)];
    let to_dirs = &to_segs[..to_segs.len().saturating_sub(1)];
    let to_file = to_segs.last().copied().unwrap_or(to_part);

    let mut common = 0usize;
    while common < from_dirs.len() && common < to_dirs.len() && from_dirs[common] == to_dirs[common]
    {
        common += 1;
    }
    let mut parts: Vec<&str> = Vec::new();
    for _ in common..from_dirs.len() {
        parts.push("..");
    }
    for &seg in &to_dirs[common..] {
        parts.push(seg);
    }
    parts.push(to_file);
    parts.join("/")
}

fn allocate_unique_part_path(
    existing_entries: &mut BTreeSet<String>,
    preferred_path: &str,
) -> String {
    if existing_entries.insert(preferred_path.to_string()) {
        return preferred_path.to_string();
    }
    let (dir, file) = match preferred_path.rsplit_once('/') {
        Some((d, f)) => (Some(d), f),
        None => (None, preferred_path),
    };
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (file, None),
    };
    let stem_prefix = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let has_trailing_digits = stem_prefix.len() < stem.len() && !stem_prefix.is_empty();
    let mut idx = if has_trailing_digits {
        stem[stem_prefix.len()..].parse::<usize>().unwrap_or(1) + 1
    } else {
        2
    };
    loop {
        let new_stem = if has_trailing_digits {
            format!("{stem_prefix}{idx}")
        } else {
            format!("{stem}_{idx}")
        };
        let new_file = match ext {
            Some(e) => format!("{new_stem}.{e}"),
            None => new_stem,
        };
        let candidate = match dir {
            Some(d) => format!("{d}/{new_file}"),
            None => new_file,
        };
        if existing_entries.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

#[derive(Default)]
struct PartContentTypes {
    defaults: HashMap<String, String>,
    overrides: HashMap<String, String>,
}

fn parse_content_types_map(ct_xml: &str) -> PartContentTypes {
    let mut out = PartContentTypes::default();
    let mut reader = Reader::from_str(ct_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => match e.local_name().as_ref() {
                "Default" => {
                    if let (Some(ext), Some(ct)) = (
                        wordx_span::attr_value_strict(e, "Extension"),
                        wordx_span::attr_value_strict(e, "ContentType"),
                    ) {
                        out.defaults.insert(ext.to_ascii_lowercase(), ct);
                    }
                }
                "Override" => {
                    if let (Some(part), Some(ct)) = (
                        wordx_span::attr_value_strict(e, "PartName"),
                        wordx_span::attr_value_strict(e, "ContentType"),
                    ) {
                        out.overrides.insert(part.to_ascii_lowercase(), ct);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    out
}

fn fallback_part_override_content_type(part_path: &str) -> Option<&'static str> {
    let lower = part_path.to_ascii_lowercase();
    if lower.starts_with("word/charts/chart") && lower.ends_with(".xml") {
        Some("application/vnd.openxmlformats-officedocument.drawingml.chart+xml")
    } else if lower.starts_with("word/charts/colors") && lower.ends_with(".xml") {
        Some("application/vnd.ms-office.chartcolorstyle+xml")
    } else if lower.starts_with("word/charts/style") && lower.ends_with(".xml") {
        Some("application/vnd.ms-office.chartstyle+xml")
    } else if lower.starts_with("word/diagrams/data") && lower.ends_with(".xml") {
        Some("application/vnd.openxmlformats-officedocument.drawingml.diagramData+xml")
    } else if lower.starts_with("word/diagrams/layout") && lower.ends_with(".xml") {
        Some("application/vnd.openxmlformats-officedocument.drawingml.diagramLayout+xml")
    } else if lower.starts_with("word/diagrams/quickstyle") && lower.ends_with(".xml") {
        Some("application/vnd.openxmlformats-officedocument.drawingml.diagramStyle+xml")
    } else if lower.starts_with("word/diagrams/colors") && lower.ends_with(".xml") {
        Some("application/vnd.openxmlformats-officedocument.drawingml.diagramColors+xml")
    } else {
        None
    }
}

struct RunMarkerTrack {
    start: usize,
    child_depth: usize,
    has_other_content: bool,
    marker_spans: Vec<ByteSpan>,
}

fn strip_orphan_comment_markers(xml: &str) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    let mut run_stack: Vec<RunMarkerTrack> = Vec::new();
    let mut marker_start: Option<(usize, bool)> = None;
    let mut marker_depth = 0usize;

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
                let qn_str = qn.as_ref();
                if marker_start.is_some() {
                    marker_depth += 1;
                    continue;
                }
                if matches!(
                    qn_str,
                    "w:commentRangeStart" | "w:commentRangeEnd" | "w:commentReference"
                ) {
                    marker_start = Some((ev_start, !run_stack.is_empty()));
                    marker_depth = 0;
                    continue;
                }
                if qn_str == "w:r" {
                    if let Some(parent) = run_stack.last_mut() {
                        if parent.child_depth == 0 {
                            parent.has_other_content = true;
                        }
                        parent.child_depth += 1;
                    }
                    run_stack.push(RunMarkerTrack {
                        start: ev_start,
                        child_depth: 0,
                        has_other_content: false,
                        marker_spans: Vec::new(),
                    });
                } else if let Some(cur) = run_stack.last_mut() {
                    if cur.child_depth == 0 && qn_str != "w:rPr" {
                        cur.has_other_content = true;
                    }
                    cur.child_depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if marker_start.is_some() {
                    continue;
                }
                let qn = e.name();
                let qn_str = qn.as_ref();
                if matches!(
                    qn_str,
                    "w:commentRangeStart" | "w:commentRangeEnd" | "w:commentReference"
                ) {
                    let sp = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    if let Some(cur) = run_stack.last_mut() {
                        cur.marker_spans.push(sp);
                    } else {
                        patches.delete(sp);
                    }
                } else if let Some(cur) = run_stack.last_mut() {
                    if cur.child_depth == 0 && qn_str != "w:rPr" {
                        cur.has_other_content = true;
                    }
                }
            }
            Event::End(ref e) => {
                if let Some((m_start, was_in_run)) = marker_start {
                    if marker_depth == 0 {
                        let sp = ByteSpan {
                            start: m_start,
                            end: ev_end,
                        };
                        if was_in_run {
                            if let Some(cur) = run_stack.last_mut() {
                                cur.marker_spans.push(sp);
                            }
                        } else {
                            patches.delete(sp);
                        }
                        marker_start = None;
                    } else {
                        marker_depth -= 1;
                    }
                    continue;
                }
                if run_stack.last().is_some_and(|cur| cur.child_depth == 0)
                    && e.name().as_ref() == "w:r"
                {
                    if let Some(finished) = run_stack.pop() {
                        if !finished.marker_spans.is_empty() {
                            if !finished.has_other_content {
                                patches.delete(ByteSpan {
                                    start: finished.start,
                                    end: ev_end,
                                });
                            } else {
                                for sp in &finished.marker_spans {
                                    patches.delete(*sp);
                                }
                            }
                        }
                        if let Some(parent) = run_stack.last_mut() {
                            parent.child_depth = parent.child_depth.saturating_sub(1);
                        }
                    }
                } else if let Some(cur) = run_stack.last_mut() {
                    cur.child_depth = cur.child_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        Ok(xml.to_string())
    } else {
        Ok(patches.apply(xml)?)
    }
}

fn allocate_unique_hf_path(
    existing_entries: &mut BTreeSet<String>,
    is_header: bool,
) -> (String, String) {
    let prefix = if is_header { "header" } else { "footer" };
    let mut idx = 1usize;
    loop {
        let rel_target = format!("{prefix}{idx}.xml");
        let full_path = format!("word/{rel_target}");
        if existing_entries.insert(full_path.clone()) {
            return (full_path, rel_target);
        }
        idx += 1;
    }
}

pub(crate) fn sync_root_xmlns(
    base_doc_xml: &str,
    part_doc_xml: &str,
) -> Result<String, ReviewError> {
    sync_root_xmlns_for_tag(base_doc_xml, part_doc_xml, "w:document")
}

fn sync_root_xmlns_for_tag(
    base_xml: &str,
    part_xml: &str,
    root_tag: &str,
) -> Result<String, ReviewError> {
    let Some((b_start, b_end)) = find_named_root_open_tag_span(base_xml, root_tag) else {
        return Ok(base_xml.to_string());
    };
    let Some((p_start, p_end)) = find_named_root_open_tag_span(part_xml, root_tag) else {
        return Ok(base_xml.to_string());
    };
    let base_tag = &base_xml[b_start..b_end];
    let part_tag = &part_xml[p_start..p_end];

    let mut base_xmlns: HashSet<String> = HashSet::new();
    for attr in scan_tag_attributes(base_tag) {
        if attr.name.starts_with("xmlns:") {
            base_xmlns.insert(attr.name.to_string());
        }
    }

    let mut missing = String::new();
    for attr in scan_tag_attributes(part_tag) {
        if attr.name.starts_with("xmlns:") && !base_xmlns.contains(attr.name) {
            base_xmlns.insert(attr.name.to_string());
            let decoded = unescape_xml_attr_raw(&part_tag[attr.val_start..attr.val_end]);
            missing.push(' ');
            missing.push_str(attr.name);
            missing.push_str("=\"");
            missing.push_str(&escape_xml_attr(&decoded));
            missing.push('"');
        }
    }

    if missing.is_empty() {
        return Ok(base_xml.to_string());
    }

    let insert_at = if base_tag.ends_with("/>") {
        b_end - 2
    } else {
        b_end - 1
    };
    let mut out = String::with_capacity(base_xml.len() + missing.len());
    out.push_str(&base_xml[..insert_at]);
    out.push_str(&missing);
    out.push_str(&base_xml[insert_at..]);
    verify_well_formed_xml(&out)?;
    Ok(out)
}

pub(crate) fn find_root_open_tag_span(xml: &str) -> Option<(usize, usize)> {
    find_named_root_open_tag_span(xml, "w:document")
}

fn find_named_root_open_tag_span(xml: &str, root_tag: &str) -> Option<(usize, usize)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) if e.name().as_ref() == root_tag => {
                let ev_end = reader.buffer_position() as usize;
                return Some((ev_start, ev_end));
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

fn scan_base_doc_ids(
    doc_xml: &str,
    max_bookmark_id: &mut i64,
    used_bookmark_names: &mut HashSet<String>,
    max_rev_id: &mut i64,
) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qn = e.name().as_ref().to_string();
                match qn.as_str() {
                    "w:bookmarkStart" => {
                        if let Some(id) = wordx_span::attr_value_strict(e, "w:id")
                            .and_then(|v| v.parse::<i64>().ok())
                        {
                            *max_bookmark_id = (*max_bookmark_id).max(id);
                        }
                        if let Some(name) = wordx_span::attr_value_strict(e, "w:name") {
                            used_bookmark_names.insert(name);
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some(id) = wordx_span::attr_value_strict(e, "w:id")
                            .and_then(|v| v.parse::<i64>().ok())
                        {
                            *max_bookmark_id = (*max_bookmark_id).max(id);
                        }
                    }
                    other if is_revision_id_element(other) => {
                        if let Some(id) = wordx_span::attr_value_strict(e, "w:id")
                            .and_then(|v| v.parse::<i64>().ok())
                        {
                            *max_rev_id = (*max_rev_id).max(id);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_fragment_usage(xml: &str, usage: &mut PartUsage) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qn = e.name().as_ref().to_string();
                for attr in e.attributes().flatten() {
                    if is_rid_attr_name(attr.key.as_ref()) {
                        if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                            usage.rids.insert(v.into_owned());
                        }
                    }
                }
                match qn.as_str() {
                    "w:numId" => {
                        if let Some(v) = wordx_span::attr_value_strict(e, "w:val")
                            .and_then(|s| s.parse::<u64>().ok())
                        {
                            if v > 0 {
                                usage.num_ids.insert(v);
                            }
                        }
                    }
                    "w:pStyle" | "w:rStyle" | "w:tblStyle" | "w:styleLink" | "w:numStyleLink" => {
                        if let Some(v) = wordx_span::attr_value_strict(e, "w:val") {
                            usage.style_ids.insert(v);
                        }
                    }
                    "w:footnoteReference" => {
                        if let Some(v) = wordx_span::attr_value_strict(e, "w:id")
                            .and_then(|s| s.parse::<i64>().ok())
                        {
                            if v > 0 {
                                usage.footnote_ids.insert(v);
                            }
                        }
                    }
                    "w:endnoteReference" => {
                        if let Some(v) = wordx_span::attr_value_strict(e, "w:id")
                            .and_then(|s| s.parse::<i64>().ok())
                        {
                            if v > 0 {
                                usage.endnote_ids.insert(v);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_styles_entries(styles_xml: &str) -> Result<Vec<StyleEntry>, ReviewError> {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut style_id = String::new();
    let mut style_type = String::new();
    let mut is_default = false;
    let mut name: Option<String> = None;
    let mut refs: Vec<String> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid styles.xml: {e}")))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:style" {
                    depth = 1;
                    start = ev_start;
                    style_id = wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default();
                    style_type = wordx_span::attr_value_strict(e, "w:type").unwrap_or_default();
                    is_default = wordx_span::attr_value_strict(e, "w:default")
                        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on"));
                    name = None;
                    refs.clear();
                } else if depth > 0 {
                    depth += 1;
                    match e.name().as_ref() {
                        "w:name" if depth == 2 => name = wordx_span::attr_value_strict(e, "w:val"),
                        "w:basedOn" | "w:next" | "w:link" if depth == 2 => {
                            if let Some(v) = wordx_span::attr_value_strict(e, "w:val") {
                                refs.push(v);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:style" {
                    let id = wordx_span::attr_value_strict(e, "w:styleId").unwrap_or_default();
                    if !id.is_empty() {
                        out.push(StyleEntry {
                            style_id: id,
                            style_type: wordx_span::attr_value_strict(e, "w:type")
                                .unwrap_or_default(),
                            name: None,
                            is_default: wordx_span::attr_value_strict(e, "w:default")
                                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
                            refs: Vec::new(),
                            raw_xml: styles_xml[ev_start..ev_end].to_string(),
                        });
                    }
                } else if depth == 1 {
                    match e.name().as_ref() {
                        "w:name" => name = wordx_span::attr_value_strict(e, "w:val"),
                        "w:basedOn" | "w:next" | "w:link" => {
                            if let Some(v) = wordx_span::attr_value_strict(e, "w:val") {
                                refs.push(v);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 && !style_id.is_empty() {
                    out.push(StyleEntry {
                        style_id: std::mem::take(&mut style_id),
                        style_type: std::mem::take(&mut style_type),
                        name: name.take(),
                        is_default,
                        refs: std::mem::take(&mut refs),
                        raw_xml: styles_xml[start..ev_end].to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn parse_numbering_parts(
    numbering_xml: &str,
) -> Result<(Vec<NumberingAbstract>, Vec<NumberingInstance>), ReviewError> {
    let mut reader = Reader::from_str(numbering_xml);
    reader.config_mut().trim_text(false);

    let mut abstracts = Vec::new();
    let mut instances = Vec::new();
    let mut mode = 0u8; // 1 = abstractNum, 2 = num
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut cur_id = 0u64;
    let mut cur_abs_ref: Option<u64> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid numbering.xml: {e}")))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 {
                    match e.name().as_ref() {
                        "w:abstractNum" => {
                            if let Some(id) = wordx_span::attr_value_strict(e, "w:abstractNumId")
                                .and_then(|s| s.parse::<u64>().ok())
                            {
                                mode = 1;
                                depth = 1;
                                start = ev_start;
                                cur_id = id;
                            }
                        }
                        "w:num" => {
                            if let Some(id) = wordx_span::attr_value_strict(e, "w:numId")
                                .and_then(|s| s.parse::<u64>().ok())
                            {
                                mode = 2;
                                depth = 1;
                                start = ev_start;
                                cur_id = id;
                                cur_abs_ref = None;
                            }
                        }
                        _ => {}
                    }
                } else {
                    depth += 1;
                    if mode == 2 && depth == 2 && e.name().as_ref() == "w:abstractNumId" {
                        cur_abs_ref = wordx_span::attr_value_strict(e, "w:val")
                            .and_then(|s| s.parse::<u64>().ok());
                    }
                }
            }
            Event::Empty(ref e) if depth == 1 => {
                if mode == 2 && e.name().as_ref() == "w:abstractNumId" {
                    cur_abs_ref = wordx_span::attr_value_strict(e, "w:val")
                        .and_then(|s| s.parse::<u64>().ok());
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let raw_xml = numbering_xml[start..ev_end].to_string();
                    if mode == 1 {
                        abstracts.push(NumberingAbstract {
                            id: cur_id,
                            raw_xml,
                        });
                    } else if mode == 2 {
                        instances.push(NumberingInstance {
                            id: cur_id,
                            abstract_id: cur_abs_ref,
                            raw_xml,
                        });
                    }
                    mode = 0;
                }
            }
            _ => {}
        }
    }
    Ok((abstracts, instances))
}

fn parse_notes_entries(notes_xml: &str, kind: NoteKind) -> Result<Vec<NoteEntry>, ReviewError> {
    let note_tag = match kind {
        NoteKind::Footnote => "w:footnote",
        NoteKind::Endnote => "w:endnote",
    };
    let mut reader = Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut cur_id: Option<i64> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(format!("invalid {} XML: {e}", kind.part_path())))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.name().as_ref() == note_tag {
                    depth = 1;
                    start = ev_start;
                    cur_id = wordx_span::attr_value_strict(e, "w:id")
                        .and_then(|s| s.parse::<i64>().ok());
                } else if depth > 0 {
                    depth += 1;
                }
            }
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == note_tag => {
                if let Some(id) =
                    wordx_span::attr_value_strict(e, "w:id").and_then(|s| s.parse::<i64>().ok())
                {
                    out.push(NoteEntry {
                        id,
                        raw_xml: notes_xml[ev_start..ev_end].to_string(),
                    });
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(id) = cur_id.take() {
                        out.push(NoteEntry {
                            id,
                            raw_xml: notes_xml[start..ev_end].to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn remap_abstract_num_xml(
    raw_xml: &str,
    new_abs_id: u64,
    style_id_map: &HashMap<String, String>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(raw_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        let name = match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => e.name().as_ref().to_string(),
            _ => continue,
        };
        let tag = &raw_xml[ev_start..ev_end];
        match name.as_str() {
            "w:abstractNum" => {
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:abstractNumId" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            new_abs_id.to_string(),
                        );
                    }
                }
            }
            "w:pStyle" | "w:rStyle" | "w:styleLink" | "w:numStyleLink" => {
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:val" {
                        let old = unescape_xml_attr_raw(&tag[attr.val_start..attr.val_end]);
                        if let Some(mapped) = style_id_map.get(&old) {
                            patches.replace(
                                ByteSpan {
                                    start: ev_start + attr.val_start,
                                    end: ev_start + attr.val_end,
                                },
                                escape_xml_attr(mapped),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(patches.apply(raw_xml)?)
}

fn remap_num_instance_xml(
    raw_xml: &str,
    new_num_id: u64,
    new_abs_id: Option<u64>,
    style_id_map: &HashMap<String, String>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(raw_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        let name = match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => e.name().as_ref().to_string(),
            _ => continue,
        };
        let tag = &raw_xml[ev_start..ev_end];
        if name == "w:num" {
            for attr in scan_tag_attributes(tag) {
                if attr.name == "w:numId" {
                    patches.replace(
                        ByteSpan {
                            start: ev_start + attr.val_start,
                            end: ev_start + attr.val_end,
                        },
                        new_num_id.to_string(),
                    );
                }
            }
        } else if name == "w:abstractNumId" {
            if let Some(abs_id) = new_abs_id {
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:val" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            abs_id.to_string(),
                        );
                    }
                }
            }
        } else if matches!(
            name.as_str(),
            "w:pStyle" | "w:rStyle" | "w:styleLink" | "w:numStyleLink"
        ) {
            for attr in scan_tag_attributes(tag) {
                if attr.name == "w:val" {
                    let old = unescape_xml_attr_raw(&tag[attr.val_start..attr.val_end]);
                    if let Some(mapped) = style_id_map.get(&old) {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            escape_xml_attr(mapped),
                        );
                    }
                }
            }
        }
    }
    Ok(patches.apply(raw_xml)?)
}

fn remap_style_xml(
    raw_xml: &str,
    new_style_id: Option<&str>,
    renamed_display_suffix: Option<&str>,
    strip_default: bool,
    style_id_map: &HashMap<String, String>,
    num_id_map: &HashMap<u64, u64>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(raw_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        let name = match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => e.name().as_ref().to_string(),
            _ => continue,
        };
        let tag = &raw_xml[ev_start..ev_end];
        match name.as_str() {
            "w:style" => {
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:styleId" {
                        if let Some(nid) = new_style_id {
                            patches.replace(
                                ByteSpan {
                                    start: ev_start + attr.val_start,
                                    end: ev_start + attr.val_end,
                                },
                                escape_xml_attr(nid),
                            );
                        }
                    } else if attr.name == "w:default" && strip_default {
                        patches.delete(ByteSpan {
                            start: ev_start + attr.ws_start,
                            end: ev_start + attr.attr_end,
                        });
                    }
                }
            }
            "w:name" => {
                if let Some(sfx) = renamed_display_suffix {
                    for attr in scan_tag_attributes(tag) {
                        if attr.name == "w:val" {
                            let cur = &tag[attr.val_start..attr.val_end];
                            patches.replace(
                                ByteSpan {
                                    start: ev_start + attr.val_start,
                                    end: ev_start + attr.val_end,
                                },
                                format!("{cur}{}", escape_xml_attr(sfx)),
                            );
                        }
                    }
                }
            }
            "w:basedOn" | "w:next" | "w:link" => {
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:val" {
                        let old = unescape_xml_attr_raw(&tag[attr.val_start..attr.val_end]);
                        if let Some(mapped) = style_id_map.get(&old) {
                            patches.replace(
                                ByteSpan {
                                    start: ev_start + attr.val_start,
                                    end: ev_start + attr.val_end,
                                },
                                escape_xml_attr(mapped),
                            );
                        }
                    }
                }
            }
            "w:numId" => {
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:val" {
                        if let Ok(old_num) = tag[attr.val_start..attr.val_end].parse::<u64>() {
                            if let Some(&new_num) = num_id_map.get(&old_num) {
                                patches.replace(
                                    ByteSpan {
                                        start: ev_start + attr.val_start,
                                        end: ev_start + attr.val_end,
                                    },
                                    new_num.to_string(),
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(patches.apply(raw_xml)?)
}

struct InstrRunSpan {
    content_span: ByteSpan,
    decoded: String,
}

struct ActiveField {
    in_instr_phase: bool,
    runs: Vec<InstrRunSpan>,
}

fn prescan_bookmark_names(
    fragments: &[&str],
    state: &mut MergeState,
) -> Result<HashMap<String, String>, ReviewError> {
    let mut bm_name_map: HashMap<String, String> = HashMap::new();
    let mut kept_in_part: HashSet<String> = HashSet::new();
    for xml in fragments {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e)
                    if e.name().as_ref() == "w:bookmarkStart" =>
                {
                    if let Some(decoded) = wordx_span::attr_value_strict(e, "w:name") {
                        if decoded.is_empty()
                            || bm_name_map.contains_key(&decoded)
                            || kept_in_part.contains(&decoded)
                        {
                            continue;
                        }
                        if !state.used_bookmark_names.contains(&decoded) {
                            state.used_bookmark_names.insert(decoded.clone());
                            kept_in_part.insert(decoded);
                        } else {
                            let mut k = 1usize;
                            let candidate = loop {
                                let c = format!("{decoded}_m{k}");
                                if state.used_bookmark_names.insert(c.clone()) {
                                    break c;
                                }
                                k += 1;
                            };
                            bm_name_map.insert(decoded, candidate);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(bm_name_map)
}

#[allow(clippy::too_many_arguments)]
fn remap_xml_fragment(
    xml: &str,
    state: &mut MergeState,
    rid_map: &HashMap<String, String>,
    num_id_map: &HashMap<u64, u64>,
    style_id_map: &HashMap<String, String>,
    footnote_id_map: &HashMap<i64, i64>,
    endnote_id_map: &HashMap<i64, i64>,
    bm_name_map: &HashMap<String, String>,
    note_self_id: Option<(&'static str, i64)>,
) -> Result<(String, RemapStats), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut bm_id_map: HashMap<String, String> = HashMap::new();
    let mut docpr_id_map: HashMap<String, String> = HashMap::new();
    let mut rev_id_map: HashMap<String, String> = HashMap::new();
    let mut field_stack: Vec<ActiveField> = Vec::new();
    let mut in_instr_text = false;
    let mut cur_instr_content_start = 0usize;
    let mut cur_instr_decoded = String::new();
    let mut stats = RemapStats::default();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Text(ref e) if in_instr_text => {
                cur_instr_decoded.push_str(&e.xml10_content());
            }
            Event::GeneralRef(ref e) if in_instr_text => {
                if let Ok(decoded) = wordx_span::decode_general_ref(e) {
                    cur_instr_decoded.push_str(&decoded);
                }
            }
            Event::End(ref e) => {
                if e.name().as_ref() == "w:instrText" && in_instr_text {
                    in_instr_text = false;
                    let decoded = std::mem::take(&mut cur_instr_decoded);
                    if !decoded.is_empty() && ev_start >= cur_instr_content_start {
                        let span = InstrRunSpan {
                            content_span: ByteSpan {
                                start: cur_instr_content_start,
                                end: ev_start,
                            },
                            decoded,
                        };
                        if let Some(top) = field_stack.last_mut() {
                            if top.in_instr_phase {
                                top.runs.push(span);
                            }
                        } else if !bm_name_map.is_empty() {
                            rewrite_field_runs(&[span], bm_name_map, &mut patches);
                        }
                    }
                }
            }
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                let qn = e.name().as_ref().to_string();
                let local = e.local_name().as_ref().to_string();
                if qn == "w:instrText" && !is_empty {
                    in_instr_text = true;
                    cur_instr_content_start = ev_end;
                    cur_instr_decoded.clear();
                } else if qn == "w:fldChar" {
                    match wordx_span::attr_value_strict(e, "w:fldCharType").as_deref() {
                        Some("begin") => field_stack.push(ActiveField {
                            in_instr_phase: true,
                            runs: Vec::new(),
                        }),
                        Some("separate") => {
                            if let Some(top) = field_stack.last_mut() {
                                top.in_instr_phase = false;
                            }
                        }
                        Some("end") => {
                            if let Some(finished) = field_stack.pop() {
                                if !bm_name_map.is_empty() {
                                    rewrite_field_runs(&finished.runs, bm_name_map, &mut patches);
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let tag = &xml[ev_start..ev_end];
                for attr in scan_tag_attributes(tag) {
                    let val_span = ByteSpan {
                        start: ev_start + attr.val_start,
                        end: ev_start + attr.val_end,
                    };
                    let raw_val = &tag[attr.val_start..attr.val_end];

                    if is_rid_attr_name(attr.name) {
                        let decoded_rid = unescape_xml_attr_raw(raw_val);
                        if let Some(new_rid) = rid_map.get(&decoded_rid) {
                            patches.replace(val_span, escape_xml_attr(new_rid));
                        }
                        continue;
                    }

                    match qn.as_str() {
                        "w:numId" if attr.name == "w:val" => {
                            if let Ok(old_n) = raw_val.parse::<u64>() {
                                if let Some(&new_n) = num_id_map.get(&old_n) {
                                    patches.replace(val_span, new_n.to_string());
                                }
                            }
                        }
                        "w:pStyle" | "w:rStyle" | "w:tblStyle" if attr.name == "w:val" => {
                            let decoded_style = unescape_xml_attr_raw(raw_val);
                            if let Some(mapped) = style_id_map.get(&decoded_style) {
                                patches.replace(val_span, escape_xml_attr(mapped));
                            }
                        }
                        "w:bookmarkStart" => {
                            if attr.name == "w:id" {
                                let new_id = if let Some(existing) = bm_id_map.get(raw_val) {
                                    existing.clone()
                                } else {
                                    state.max_bookmark_id += 1;
                                    let assigned = state.max_bookmark_id.to_string();
                                    bm_id_map.insert(raw_val.to_string(), assigned.clone());
                                    stats.bookmarks += 1;
                                    assigned
                                };
                                patches.replace(val_span, new_id);
                            } else if attr.name == "w:name" {
                                let decoded = wordx_span::attr_value_strict(e, "w:name")
                                    .unwrap_or_else(|| raw_val.to_string());
                                if let Some(target_name) = bm_name_map.get(&decoded) {
                                    if target_name != &decoded {
                                        patches.replace(val_span, escape_xml_attr(target_name));
                                    }
                                }
                            }
                        }
                        "w:bookmarkEnd" if attr.name == "w:id" => {
                            let new_id = if let Some(existing) = bm_id_map.get(raw_val) {
                                existing.clone()
                            } else {
                                state.max_bookmark_id += 1;
                                let assigned = state.max_bookmark_id.to_string();
                                bm_id_map.insert(raw_val.to_string(), assigned.clone());
                                stats.bookmarks += 1;
                                assigned
                            };
                            patches.replace(val_span, new_id);
                        }
                        "w:hyperlink" if attr.name == "w:anchor" => {
                            let decoded = wordx_span::attr_value_strict(e, "w:anchor")
                                .unwrap_or_else(|| raw_val.to_string());
                            if let Some(new_anchor) = bm_name_map.get(&decoded) {
                                patches.replace(val_span, escape_xml_attr(new_anchor));
                            }
                        }
                        "w:fldSimple" if attr.name == "w:instr" => {
                            if !bm_name_map.is_empty() {
                                let decoded = wordx_span::attr_value_strict(e, "w:instr")
                                    .unwrap_or_else(|| raw_val.to_string());
                                if let Some(updated_instr) =
                                    rewrite_bookmark_instr(&decoded, bm_name_map)
                                {
                                    patches.replace(val_span, escape_xml_attr(&updated_instr));
                                }
                            }
                        }
                        "w:footnoteReference" if attr.name == "w:id" => {
                            if let Ok(old_id) = raw_val.parse::<i64>() {
                                if let Some(&new_id) = footnote_id_map.get(&old_id) {
                                    patches.replace(val_span, new_id.to_string());
                                }
                            }
                        }
                        "w:endnoteReference" if attr.name == "w:id" => {
                            if let Ok(old_id) = raw_val.parse::<i64>() {
                                if let Some(&new_id) = endnote_id_map.get(&old_id) {
                                    patches.replace(val_span, new_id.to_string());
                                }
                            }
                        }
                        _ if local == "docPr"
                            && (attr.name == "id" || attr.name.ends_with(":id")) =>
                        {
                            let new_id = if let Some(existing) = docpr_id_map.get(raw_val) {
                                existing.clone()
                            } else {
                                let assigned = state.next_doc_pr_id.to_string();
                                state.next_doc_pr_id = state.next_doc_pr_id.saturating_add(1);
                                docpr_id_map.insert(raw_val.to_string(), assigned.clone());
                                stats.doc_pr += 1;
                                assigned
                            };
                            patches.replace(val_span, new_id);
                        }
                        other if is_revision_id_element(other) && attr.name == "w:id" => {
                            let new_id = if let Some(existing) = rev_id_map.get(raw_val) {
                                existing.clone()
                            } else {
                                state.max_rev_id += 1;
                                let assigned = state.max_rev_id.to_string();
                                rev_id_map.insert(raw_val.to_string(), assigned.clone());
                                assigned
                            };
                            patches.replace(val_span, new_id);
                        }
                        _ => {
                            if let Some((tag_name, new_nid)) = note_self_id {
                                if qn == tag_name && attr.name == "w:id" {
                                    patches.replace(val_span, new_nid.to_string());
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !bm_name_map.is_empty() {
        while let Some(unclosed) = field_stack.pop() {
            rewrite_field_runs(&unclosed.runs, bm_name_map, &mut patches);
        }
    }

    Ok((patches.apply(xml)?, stats))
}

struct FieldToken<'a> {
    unquoted: &'a str,
    val_start: usize,
    val_end: usize,
    is_quoted: bool,
}

fn scan_field_tokens(instr: &str) -> Vec<FieldToken<'_>> {
    let bytes = instr.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' {
            let val_start = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let val_end = i;
            if i < bytes.len() && bytes[i] == b'"' {
                i += 1;
            }
            tokens.push(FieldToken {
                unquoted: &instr[val_start..val_end],
                val_start,
                val_end,
                is_quoted: true,
            });
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            tokens.push(FieldToken {
                unquoted: &instr[start..i],
                val_start: start,
                val_end: i,
                is_quoted: false,
            });
        }
    }
    tokens
}

fn find_bookmark_target_span(instr: &str) -> Option<(usize, usize, &str)> {
    let tokens = scan_field_tokens(instr);
    let first = tokens.first()?;
    if first.is_quoted {
        return None;
    }
    if first.unquoted.eq_ignore_ascii_case("REF")
        || first.unquoted.eq_ignore_ascii_case("PAGEREF")
        || first.unquoted.eq_ignore_ascii_case("NOTEREF")
    {
        let mut iter = tokens.iter().skip(1);
        while let Some(tok) = iter.next() {
            if !tok.is_quoted && tok.unquoted.starts_with('\\') {
                if matches!(tok.unquoted, "\\*" | "\\#" | "\\@" | "\\d" | "\\D") {
                    let _ = iter.next();
                }
                continue;
            }
            if !tok.unquoted.is_empty() {
                return Some((tok.val_start, tok.val_end, tok.unquoted));
            }
        }
        None
    } else if first.unquoted.eq_ignore_ascii_case("HYPERLINK") {
        let mut iter = tokens.iter().skip(1);
        while let Some(tok) = iter.next() {
            if !tok.is_quoted && tok.unquoted.eq_ignore_ascii_case("\\l") {
                if let Some(target) = iter.next() {
                    if (target.is_quoted || !target.unquoted.starts_with('\\'))
                        && !target.unquoted.is_empty()
                    {
                        return Some((target.val_start, target.val_end, target.unquoted));
                    }
                }
                return None;
            }
            if !tok.is_quoted
                && (tok.unquoted.eq_ignore_ascii_case("\\o")
                    || tok.unquoted.eq_ignore_ascii_case("\\t")
                    || tok.unquoted == "\\*")
            {
                let _ = iter.next();
            }
        }
        None
    } else {
        None
    }
}

fn rewrite_bookmark_instr(txt: &str, bm_name_map: &HashMap<String, String>) -> Option<String> {
    let (start, end, target) = find_bookmark_target_span(txt)?;
    let mapped = bm_name_map.get(target)?;
    if mapped == target {
        return None;
    }
    let prefix = txt.get(..start)?;
    let suffix = txt.get(end..)?;
    Some(format!("{prefix}{mapped}{suffix}"))
}

fn rewrite_field_runs(
    runs: &[InstrRunSpan],
    bm_name_map: &HashMap<String, String>,
    patches: &mut PatchSet,
) {
    if runs.is_empty() || bm_name_map.is_empty() {
        return;
    }
    let mut full_instr = String::new();
    let mut offsets: Vec<(usize, usize)> = Vec::with_capacity(runs.len());
    for run in runs {
        let start = full_instr.len();
        full_instr.push_str(&run.decoded);
        offsets.push((start, full_instr.len()));
    }
    let Some((t_start, t_end, old_name)) = find_bookmark_target_span(&full_instr) else {
        return;
    };
    let Some(new_name) = bm_name_map.get(old_name) else {
        return;
    };
    if new_name == old_name {
        return;
    }
    let matching: Vec<usize> = offsets
        .iter()
        .enumerate()
        .filter_map(|(idx, &(r_start, r_end))| (r_end > t_start && r_start < t_end).then_some(idx))
        .collect();
    let (Some(&first_idx), Some(&last_idx)) = (matching.first(), matching.last()) else {
        return;
    };
    for &idx in &matching {
        let (r_start, _) = offsets[idx];
        let run = &runs[idx];
        let local_prefix = if t_start > r_start {
            run.decoded.get(..(t_start - r_start)).unwrap_or("")
        } else {
            ""
        };
        let local_suffix = if t_end < offsets[idx].1 {
            run.decoded.get((t_end - r_start)..).unwrap_or("")
        } else {
            ""
        };
        let updated = if idx == first_idx && idx == last_idx {
            format!("{local_prefix}{new_name}{local_suffix}")
        } else if idx == first_idx {
            format!("{local_prefix}{new_name}")
        } else if idx == last_idx {
            local_suffix.to_string()
        } else {
            String::new()
        };
        patches.replace(run.content_span, wordx_span::escape_xml_text(&updated));
    }
}

fn count_top_level_elements(fragment: &str) -> Result<usize, ReviewError> {
    let mut reader = Reader::from_str(fragment);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut count = 0usize;
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(_) => {
                if depth == 0 {
                    count += 1;
                }
                depth += 1;
            }
            Event::Empty(_) => {
                if depth == 0 {
                    count += 1;
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(count)
}

#[allow(clippy::too_many_arguments)]
fn copy_related_part_with_deps<P: MergePackageRead, B: MergePackageWrite>(
    part_pkg: &P,
    base_pkg: &mut B,
    src_part: &str,
    rel_type: &str,
    part_ct: &PartContentTypes,
    existing_entries: &mut BTreeSet<String>,
    base_ct_xml: &mut String,
    copied_parts: &mut HashMap<String, String>,
    media_copied: &mut usize,
) -> Result<String, ReviewError> {
    if let Some(existing_dest) = copied_parts.get(src_part) {
        return Ok(existing_dest.clone());
    }

    if is_media_rel_or_path(rel_type, src_part) {
        let bytes = part_pkg.read_part_bytes(src_part)?;
        let ext = src_part.rsplit('.').next().unwrap_or("png");
        let (dest_part, _) = allocate_unique_media(existing_entries, ext);
        base_pkg.set_part_bytes(&dest_part, bytes);
        let ct_open = ensure_open_root(base_ct_xml, "Types")?;
        let (ct_out, _) = ensure_image_content_type(&ct_open, ext, media_mime_for_ext(ext))?;
        *base_ct_xml = ct_out;
        *media_copied += 1;
        copied_parts.insert(src_part.to_string(), dest_part.clone());
        return Ok(dest_part);
    }

    let dest_part = allocate_unique_part_path(existing_entries, src_part);
    copied_parts.insert(src_part.to_string(), dest_part.clone());
    let bytes = part_pkg.read_part_bytes(src_part)?;
    base_pkg.set_part_bytes(&dest_part, bytes);

    let src_override_key = format!("/{src_part}").to_ascii_lowercase();
    if let Some(ct) = part_ct
        .overrides
        .get(&src_override_key)
        .map(String::as_str)
        .or_else(|| fallback_part_override_content_type(src_part))
    {
        let (ct_out, _) = ensure_ct_override(base_ct_xml, &dest_part, ct)?;
        *base_ct_xml = ct_out;
    } else if let Some((_, ext)) = dest_part.rsplit_once('.') {
        let ext_lower = ext.to_ascii_lowercase();
        if let Some(ct) =
            part_ct
                .defaults
                .get(&ext_lower)
                .map(String::as_str)
                .or(if ext_lower == "xlsx" {
                    Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
                } else {
                    None
                })
        {
            let ct_open = ensure_open_root(base_ct_xml, "Types")?;
            let (ct_out, _) = ensure_image_content_type(&ct_open, &ext_lower, ct)?;
            *base_ct_xml = ct_out;
        }
    }

    let src_rels_path = rels_path_for_part(src_part);
    if part_pkg.has_part(&src_rels_path) {
        let src_rels_xml = part_pkg.read_part_string(&src_rels_path)?;
        let mut sub_tags = Vec::new();
        for sub_rel in parse_rels(&src_rels_xml)? {
            if sub_rel
                .target_mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("External"))
            {
                sub_tags.push(format!(
                    r#"<Relationship Id="{}" Type="{}" Target="{}" TargetMode="External"/>"#,
                    escape_xml_attr(&sub_rel.id),
                    escape_xml_attr(&sub_rel.rel_type),
                    escape_xml_attr(&sub_rel.target),
                ));
                continue;
            }
            if sub_rel.target.starts_with('#') {
                sub_tags.push(format!(
                    r#"<Relationship Id="{}" Type="{}" Target="{}"/>"#,
                    escape_xml_attr(&sub_rel.id),
                    escape_xml_attr(&sub_rel.rel_type),
                    escape_xml_attr(&sub_rel.target),
                ));
                continue;
            }
            let sub_resolved = resolve_rel_target(src_part, &sub_rel.target);
            if part_pkg.has_part(&sub_resolved) {
                let sub_dest = copy_related_part_with_deps(
                    part_pkg,
                    base_pkg,
                    &sub_resolved,
                    &sub_rel.rel_type,
                    part_ct,
                    existing_entries,
                    base_ct_xml,
                    copied_parts,
                    media_copied,
                )?;
                let rel_target = relative_rel_target(&dest_part, &sub_dest);
                sub_tags.push(format!(
                    r#"<Relationship Id="{}" Type="{}" Target="{}"/>"#,
                    escape_xml_attr(&sub_rel.id),
                    escape_xml_attr(&sub_rel.rel_type),
                    escape_xml_attr(&rel_target),
                ));
            }
        }
        if !sub_tags.is_empty() {
            let dest_rels_path = rels_path_for_part(&dest_part);
            let dest_rels_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}</Relationships>"#,
                sub_tags.concat()
            );
            base_pkg.set_part_string(&dest_rels_path, &dest_rels_xml);
        }
    }

    Ok(dest_part)
}

struct RelCopyCtx<'a, P: MergePackageRead, B: MergePackageWrite> {
    part_pkg: &'a P,
    base_pkg: &'a mut B,
    part_ct: &'a PartContentTypes,
    existing_entries: &'a mut BTreeSet<String>,
    base_ct_xml: &'a mut String,
    copied_parts: &'a mut HashMap<String, String>,
    media_copied: &'a mut usize,
}

fn copy_single_rel_for_part<P: MergePackageRead, B: MergePackageWrite>(
    ctx: &mut RelCopyCtx<'_, P, B>,
    rel: &RelRecord,
    owner_part_path: &str,
    dest_owner_part_path: &str,
    max_id: &mut usize,
) -> Result<Option<(String, String)>, ReviewError> {
    if rel
        .target_mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("External"))
    {
        *max_id += 1;
        let new_rid = format!("rId{}", *max_id);
        let tag = format!(
            r#"<Relationship Id="{}" Type="{}" Target="{}" TargetMode="External"/>"#,
            escape_xml_attr(&new_rid),
            escape_xml_attr(&rel.rel_type),
            escape_xml_attr(&rel.target),
        );
        return Ok(Some((tag, new_rid)));
    }
    if rel.target.starts_with('#') {
        *max_id += 1;
        let new_rid = format!("rId{}", *max_id);
        let tag = format!(
            r#"<Relationship Id="{}" Type="{}" Target="{}"/>"#,
            escape_xml_attr(&new_rid),
            escape_xml_attr(&rel.rel_type),
            escape_xml_attr(&rel.target),
        );
        return Ok(Some((tag, new_rid)));
    }
    let resolved = resolve_rel_target(owner_part_path, &rel.target);
    if !ctx.part_pkg.has_part(&resolved) {
        return Ok(None);
    }
    let dest_part = copy_related_part_with_deps(
        ctx.part_pkg,
        ctx.base_pkg,
        &resolved,
        &rel.rel_type,
        ctx.part_ct,
        ctx.existing_entries,
        ctx.base_ct_xml,
        ctx.copied_parts,
        ctx.media_copied,
    )?;
    let rel_target = relative_rel_target(dest_owner_part_path, &dest_part);
    *max_id += 1;
    let new_rid = format!("rId{}", *max_id);
    let tag = format!(
        r#"<Relationship Id="{}" Type="{}" Target="{}"/>"#,
        escape_xml_attr(&new_rid),
        escape_xml_attr(&rel.rel_type),
        escape_xml_attr(&rel_target),
    );
    Ok(Some((tag, new_rid)))
}

#[allow(clippy::too_many_arguments)]
fn copy_media_and_rels_for_xml_part<P: MergePackageRead, B: MergePackageWrite>(
    part_pkg: &P,
    base_pkg: &mut B,
    rels_part_path: &str,
    owner_part_path: &str,
    dest_owner_part_path: &str,
    used_rids: &BTreeSet<String>,
    part_ct: &PartContentTypes,
    existing_entries: &mut BTreeSet<String>,
    base_ct_xml: &mut String,
    copied_parts: &mut HashMap<String, String>,
) -> Result<(String, HashMap<String, String>, usize), ReviewError> {
    if !part_pkg.has_part(rels_part_path) {
        return Ok((
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string(),
            HashMap::new(),
            0,
        ));
    }
    let src_rels_xml = part_pkg.read_part_string(rels_part_path)?;
    let rels = parse_rels(&src_rels_xml)?;
    let mut max_id = 0usize;
    let mut new_tags = Vec::new();
    let mut rid_map = HashMap::new();
    let mut media_copied = 0usize;
    let mut ctx = RelCopyCtx {
        part_pkg,
        base_pkg,
        part_ct,
        existing_entries,
        base_ct_xml,
        copied_parts,
        media_copied: &mut media_copied,
    };

    for rel in rels {
        if !used_rids.contains(&rel.id) {
            continue;
        }
        if let Some((tag, new_rid)) = copy_single_rel_for_part(
            &mut ctx,
            &rel,
            owner_part_path,
            dest_owner_part_path,
            &mut max_id,
        )? {
            new_tags.push(tag);
            rid_map.insert(rel.id, new_rid);
        }
    }

    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}</Relationships>"#,
        new_tags.concat()
    );
    Ok((xml, rid_map, media_copied))
}

fn merge_notes_rels<P: MergePackageRead, B: MergePackageWrite>(
    ctx: &mut RelCopyCtx<'_, P, B>,
    kind: NoteKind,
    used_rids: &BTreeSet<String>,
    base_notes_rels_xml: &mut Option<String>,
    base_notes_rels_dirty: &mut bool,
    max_note_rid: &mut usize,
    rels_remapped: &mut usize,
) -> Result<HashMap<String, String>, ReviewError> {
    let owner_part = kind.part_path();
    let rels_part = rels_path_for_part(owner_part);
    if used_rids.is_empty() || !ctx.part_pkg.has_part(&rels_part) {
        return Ok(HashMap::new());
    }
    let src_rels_xml = ctx.part_pkg.read_part_string(&rels_part)?;
    let rels = parse_rels(&src_rels_xml)?;
    let mut appended_tags = Vec::new();
    let mut rid_map = HashMap::new();
    for rel in rels {
        if !used_rids.contains(&rel.id) {
            continue;
        }
        if let Some((tag, new_rid)) =
            copy_single_rel_for_part(ctx, &rel, owner_part, owner_part, max_note_rid)?
        {
            appended_tags.push(tag);
            rid_map.insert(rel.id, new_rid);
            *rels_remapped += 1;
        }
    }
    if !appended_tags.is_empty() {
        let cur_rels = base_notes_rels_xml.get_or_insert_with(|| {
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
        });
        *cur_rels = append_rels_entries(cur_rels, &appended_tags)?;
        *base_notes_rels_dirty = true;
    }
    Ok(rid_map)
}

struct NoteRemapMaps<'a> {
    num_id_map: &'a HashMap<u64, u64>,
    style_id_map: &'a HashMap<String, String>,
    bm_name_map: &'a HashMap<String, String>,
}

fn materialize_merged_notes<P: MergePackageRead, B: MergePackageWrite>(
    part_pkg: &P,
    base_pkg: &mut B,
    kind: NoteKind,
    notes: &SelectedNotes,
    note_id_map: &HashMap<i64, i64>,
    maps: &NoteRemapMaps<'_>,
    part_ct: &PartContentTypes,
    state: &mut MergeState,
    copied_parts: &mut HashMap<String, String>,
    media_copied: &mut usize,
    rels_remapped: &mut usize,
) -> Result<(), ReviewError> {
    let (base_notes_rels_xml, base_notes_rels_dirty, max_note_rid) = match kind {
        NoteKind::Footnote => (
            &mut state.base_footnotes_rels_xml,
            &mut state.base_footnotes_rels_dirty,
            &mut state.max_fn_rid,
        ),
        NoteKind::Endnote => (
            &mut state.base_endnotes_rels_xml,
            &mut state.base_endnotes_rels_dirty,
            &mut state.max_en_rid,
        ),
    };
    let note_rid_map = {
        let mut ctx = RelCopyCtx {
            part_pkg,
            base_pkg,
            part_ct,
            existing_entries: &mut state.existing_entries,
            base_ct_xml: &mut state.base_ct_xml,
            copied_parts,
            media_copied,
        };
        merge_notes_rels(
            &mut ctx,
            kind,
            &notes.used_rids,
            base_notes_rels_xml,
            base_notes_rels_dirty,
            max_note_rid,
            rels_remapped,
        )?
    };
    let (note_tag, root_tag, close_tag) = match kind {
        NoteKind::Footnote => ("w:footnote", "w:footnotes", "</w:footnotes>"),
        NoteKind::Endnote => ("w:endnote", "w:endnotes", "</w:endnotes>"),
    };
    let empty_notes: HashMap<i64, i64> = HashMap::new();
    let mut appended = Vec::with_capacity(notes.entries.len());
    for (old_id, clean_note) in &notes.entries {
        if let Some(&new_id) = note_id_map.get(old_id) {
            let (remapped_note, _) = remap_xml_fragment(
                clean_note,
                state,
                &note_rid_map,
                maps.num_id_map,
                maps.style_id_map,
                &empty_notes,
                &empty_notes,
                maps.bm_name_map,
                Some((note_tag, new_id)),
            )?;
            appended.push(remapped_note);
        }
    }
    if appended.is_empty() {
        return Ok(());
    }
    let existing = match kind {
        NoteKind::Footnote => &state.base_footnotes_xml,
        NoteKind::Endnote => &state.base_endnotes_xml,
    };
    let cur = ensure_base_notes_part(
        existing,
        kind,
        &mut state.base_ct_xml,
        &mut state.base_rels_xml,
        &mut state.max_rid,
    )?;
    let synced = sync_root_xmlns_for_tag(&cur, &notes.src_xml, root_tag)?;
    let updated = insert_before_closing_tag(&synced, close_tag, &appended.concat())?;
    match kind {
        NoteKind::Footnote => state.base_footnotes_xml = Some(updated),
        NoteKind::Endnote => state.base_endnotes_xml = Some(updated),
    }
    Ok(())
}

struct SelectedNotes {
    src_xml: String,
    entries: Vec<(i64, String)>,
    used_rids: BTreeSet<String>,
    style_ids: BTreeSet<String>,
    num_ids: BTreeSet<u64>,
}

fn collect_selected_notes<P: MergePackageRead>(
    part_pkg: &P,
    kind: NoteKind,
    used_ids: &BTreeSet<i64>,
) -> Result<Option<SelectedNotes>, ReviewError> {
    let part_path = kind.part_path();
    if used_ids.is_empty() || !part_pkg.has_part(part_path) {
        return Ok(None);
    }
    let src_xml = part_pkg.read_part_string(part_path)?;
    let mut entries = Vec::new();
    let mut used_rids = BTreeSet::new();
    let mut style_ids = BTreeSet::new();
    let mut num_ids = BTreeSet::new();
    for note in parse_notes_entries(&src_xml, kind)? {
        if note.id > 0 && used_ids.contains(&note.id) {
            let clean_note = strip_orphan_comment_markers(&note.raw_xml)?;
            let mut note_usage = PartUsage::default();
            collect_fragment_usage(&clean_note, &mut note_usage)?;
            style_ids.extend(note_usage.style_ids);
            num_ids.extend(note_usage.num_ids);
            used_rids.extend(note_usage.rids);
            entries.push((note.id, clean_note));
        }
    }
    if entries.is_empty() {
        Ok(None)
    } else {
        Ok(Some(SelectedNotes {
            src_xml,
            entries,
            used_rids,
            style_ids,
            num_ids,
        }))
    }
}

fn find_insert_before_tags(
    xml: &str,
    stop_tags: &[&str],
    closing_tag: &str,
) -> Result<usize, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                if stop_tags.contains(&e.name().as_ref()) {
                    return Ok(ev_start);
                }
            }
            Event::End(ref e) if e.name().as_ref() == closing_tag => {
                return Ok(ev_start);
            }
            _ => {}
        }
    }
    Err(ReviewError::Xml(format!("missing </{closing_tag}>")))
}

fn ensure_base_notes_part(
    existing: &Option<String>,
    kind: NoteKind,
    ct_xml: &mut String,
    rels_xml: &mut String,
    max_rid: &mut usize,
) -> Result<String, ReviewError> {
    let ct_open = ensure_open_root(ct_xml, "Types")?;
    let (ct_out, _) = ensure_notes_in_content_types(&ct_open, kind)?;
    *ct_xml = ct_out;
    let rels_open = ensure_open_root(rels_xml, "Relationships")?;
    let (rels_out, changed) = ensure_notes_in_rels(&rels_open, kind)?;
    if changed {
        *rels_xml = rels_out;
        *max_rid = (*max_rid).max(max_rid_in_rels(&parse_rels(rels_xml)?));
    }
    if let Some(xml) = existing {
        return Ok(xml.clone());
    }
    let root = match kind {
        NoteKind::Footnote => "w:footnotes",
        NoteKind::Endnote => "w:endnotes",
    };
    let tag = match kind {
        NoteKind::Footnote => "w:footnote",
        NoteKind::Endnote => "w:endnote",
    };
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><{root} xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><{tag} w:type="separator" w:id="-1"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p></{tag}><{tag} w:type="continuationSeparator" w:id="0"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:continuationSeparator/></w:r></w:p></{tag}></{root}>"#
    ))
}

fn insert_before_closing_tag(
    xml: &str,
    close_tag: &str,
    insertion: &str,
) -> Result<String, ReviewError> {
    if insertion.is_empty() {
        return Ok(xml.to_string());
    }
    let trimmed = close_tag.trim_start_matches("</").trim_end_matches('>');
    let local_name = trimmed.rsplit(':').next().unwrap_or(trimmed);
    let expanded = ensure_open_root(xml, local_name)?;
    let pos = expanded
        .rfind(close_tag)
        .ok_or_else(|| ReviewError::Xml(format!("missing closing tag {close_tag}")))?;
    let mut patches = PatchSet::new();
    patches.insert_at(pos, insertion);
    Ok(patches.apply(&expanded)?)
}

fn init_merge_state<B: MergePackageWrite>(
    base_pkg: &B,
    base_doc_xml: &str,
) -> Result<MergeState, ReviewError> {
    let existing_entries: BTreeSet<String> = base_pkg.part_names().into_iter().collect();
    let base_ct_xml = base_pkg.read_part_string("[Content_Types].xml")?;
    let base_rels_xml = if base_pkg.has_part("word/_rels/document.xml.rels") {
        base_pkg.read_part_string("word/_rels/document.xml.rels")?
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };
    let parsed_base_rels = parse_rels(&base_rels_xml)?;
    let max_rid = max_rid_in_rels(&parsed_base_rels);

    let base_styles_xml = if base_pkg.has_part("word/styles.xml") {
        Some(base_pkg.read_part_string("word/styles.xml")?)
    } else {
        None
    };
    let mut base_style_ids = HashSet::new();
    let mut base_style_raw = HashMap::new();
    let mut base_default_style_types = HashSet::new();
    let mut all_style_ids = HashSet::new();
    if let Some(ref sxml) = base_styles_xml {
        for st in parse_styles_entries(sxml)? {
            base_style_ids.insert(st.style_id.clone());
            all_style_ids.insert(st.style_id.clone());
            if st.is_default && !st.style_type.is_empty() {
                base_default_style_types.insert(st.style_type.clone());
            }
            base_style_raw.insert(st.style_id, st.raw_xml);
        }
    }

    let base_numbering_xml = if base_pkg.has_part("word/numbering.xml") {
        Some(base_pkg.read_part_string("word/numbering.xml")?)
    } else {
        None
    };
    let mut max_abs_num_id = 0u64;
    let mut max_num_id = 0u64;
    if let Some(ref nxml) = base_numbering_xml {
        let (abs_list, num_list) = parse_numbering_parts(nxml)?;
        for a in abs_list {
            max_abs_num_id = max_abs_num_id.max(a.id);
        }
        for n in num_list {
            max_num_id = max_num_id.max(n.id);
        }
    }

    let base_footnotes_xml = if base_pkg.has_part("word/footnotes.xml") {
        Some(base_pkg.read_part_string("word/footnotes.xml")?)
    } else {
        None
    };
    let mut max_footnote_id = 0i64;
    if let Some(ref fxml) = base_footnotes_xml {
        for n in parse_notes_entries(fxml, NoteKind::Footnote)? {
            max_footnote_id = max_footnote_id.max(n.id);
        }
    }
    let base_footnotes_rels_xml = if base_pkg.has_part("word/_rels/footnotes.xml.rels") {
        Some(base_pkg.read_part_string("word/_rels/footnotes.xml.rels")?)
    } else {
        None
    };
    let max_fn_rid = base_footnotes_rels_xml
        .as_deref()
        .map(parse_rels)
        .transpose()?
        .map(|r| max_rid_in_rels(&r))
        .unwrap_or(0);

    let base_endnotes_xml = if base_pkg.has_part("word/endnotes.xml") {
        Some(base_pkg.read_part_string("word/endnotes.xml")?)
    } else {
        None
    };
    let mut max_endnote_id = 0i64;
    if let Some(ref exml) = base_endnotes_xml {
        for n in parse_notes_entries(exml, NoteKind::Endnote)? {
            max_endnote_id = max_endnote_id.max(n.id);
        }
    }
    let base_endnotes_rels_xml = if base_pkg.has_part("word/_rels/endnotes.xml.rels") {
        Some(base_pkg.read_part_string("word/_rels/endnotes.xml.rels")?)
    } else {
        None
    };
    let max_en_rid = base_endnotes_rels_xml
        .as_deref()
        .map(parse_rels)
        .transpose()?
        .map(|r| max_rid_in_rels(&r))
        .unwrap_or(0);

    let mut max_bookmark_id = -1i64;
    let mut used_bookmark_names = HashSet::new();
    let mut max_rev_id = 0i64;
    scan_base_doc_ids(
        base_doc_xml,
        &mut max_bookmark_id,
        &mut used_bookmark_names,
        &mut max_rev_id,
    )?;
    if let Some(ref fxml) = base_footnotes_xml {
        scan_base_doc_ids(
            fxml,
            &mut max_bookmark_id,
            &mut used_bookmark_names,
            &mut max_rev_id,
        )?;
    }
    if let Some(ref exml) = base_endnotes_xml {
        scan_base_doc_ids(
            exml,
            &mut max_bookmark_id,
            &mut used_bookmark_names,
            &mut max_rev_id,
        )?;
    }

    // Read only XML header/footer parts (never word/media/*) to compute safe docPr ceiling.
    let mut docpr_xml_owned: Vec<String> = Vec::new();
    for entry in &existing_entries {
        if (entry.starts_with("word/header") || entry.starts_with("word/footer"))
            && entry.ends_with(".xml")
        {
            if let Ok(xml) = base_pkg.read_part_string(entry) {
                scan_base_doc_ids(
                    &xml,
                    &mut max_bookmark_id,
                    &mut used_bookmark_names,
                    &mut max_rev_id,
                )?;
                docpr_xml_owned.push(xml);
            }
        }
    }
    let mut xml_refs: Vec<&str> = Vec::with_capacity(3 + docpr_xml_owned.len());
    xml_refs.push(base_doc_xml);
    if let Some(ref fxml) = base_footnotes_xml {
        xml_refs.push(fxml.as_str());
    }
    if let Some(ref exml) = base_endnotes_xml {
        xml_refs.push(exml.as_str());
    }
    for s in &docpr_xml_owned {
        xml_refs.push(s.as_str());
    }
    let next_doc_pr_id = next_doc_pr_id_across_parts(&xml_refs);

    Ok(MergeState {
        existing_entries,
        base_ct_xml,
        base_rels_xml,
        max_rid,
        base_styles_xml,
        base_style_ids,
        base_style_raw,
        base_default_style_types,
        all_style_ids,
        base_numbering_xml,
        max_abs_num_id,
        max_num_id,
        base_footnotes_xml,
        base_footnotes_rels_xml,
        base_footnotes_rels_dirty: false,
        max_fn_rid,
        max_footnote_id,
        base_endnotes_xml,
        base_endnotes_rels_xml,
        base_endnotes_rels_dirty: false,
        max_en_rid,
        max_endnote_id,
        max_bookmark_id,
        used_bookmark_names,
        next_doc_pr_id,
        max_rev_id,
    })
}

/// Concatenates one or more OOXML packages (`part_pkgs`) onto `base_pkg` in order,
/// remapping relationship IDs, media filenames, numbering IDs, bookmarks, `<wp:docPr>` IDs,
/// optional colliding styles, and footnotes/endnotes while leaving untouched base media entries
/// unopened for ZIP streaming passthrough on save.
pub fn merge_packages<B: MergePackageWrite, P: MergePackageRead>(
    base_pkg: &mut B,
    part_pkgs: &[&P],
    opts: &MergeOptions,
) -> Result<MergeReport, ReviewError> {
    if part_pkgs.is_empty() {
        return Ok(MergeReport {
            parts_merged: 0,
            break_kind: opts.break_kind.as_str().to_string(),
            preserve_styles: opts.preserve_styles,
            total_rels_remapped: 0,
            total_media_copied: 0,
            total_numbering_remapped: 0,
            total_bookmarks_remapped: 0,
            total_doc_pr_remapped: 0,
            total_styles_imported: 0,
            total_styles_remapped: 0,
            total_notes_remapped: 0,
            part_summaries: Vec::new(),
        });
    }

    let mut base_doc_xml = base_pkg.read_part_string("word/document.xml")?;
    let mut state = init_merge_state(base_pkg, &base_doc_xml)?;

    let mut appended_chunks: Vec<String> = Vec::new();
    let mut summaries: Vec<MergedPartSummary> = Vec::with_capacity(part_pkgs.len());

    let (base_open_end, base_close_start) = find_body_bounds(&base_doc_xml).ok_or_else(|| {
        ReviewError::Xml("missing <w:body>...</w:body> in base word/document.xml".to_string())
    })?;
    let base_slots = find_body_section_slots(&base_doc_xml)?;
    let base_trailing_slot = base_slots.last().filter(|s| s.is_body_trailing).cloned();
    let base_content_end = base_trailing_slot
        .as_ref()
        .map(|s| s.span.start)
        .unwrap_or(base_close_start);
    let mut has_prior_content = !base_doc_xml[base_open_end..base_content_end]
        .trim()
        .is_empty();
    let mut current_sect_pr = base_trailing_slot
        .as_ref()
        .map(|s| s.span.slice(&base_doc_xml).to_string());

    for (part_idx, part_pkg) in part_pkgs.iter().enumerate() {
        let part_doc_xml = part_pkg.read_part_string("word/document.xml")?;
        base_doc_xml = sync_root_xmlns(&base_doc_xml, &part_doc_xml)?;

        let (p_open_end, p_close_start) = find_body_bounds(&part_doc_xml).ok_or_else(|| {
            ReviewError::Xml(format!(
                "missing <w:body>...</w:body> in part[{part_idx}] word/document.xml"
            ))
        })?;
        let p_slots = find_body_section_slots(&part_doc_xml)?;
        let p_trailing_slot = p_slots.last().filter(|s| s.is_body_trailing).cloned();
        let p_content_end = p_trailing_slot
            .as_ref()
            .map(|s| s.span.start)
            .unwrap_or(p_close_start);

        let raw_part_body_owned =
            strip_orphan_comment_markers(&part_doc_xml[p_open_end..p_content_end])?;
        let raw_part_body = raw_part_body_owned.as_str();
        let raw_part_sect = match p_trailing_slot.as_ref() {
            Some(s) => Some(strip_orphan_comment_markers(s.span.slice(&part_doc_xml))?),
            None => None,
        };
        let part_ct = if part_pkg.has_part("[Content_Types].xml") {
            parse_content_types_map(&part_pkg.read_part_string("[Content_Types].xml")?)
        } else {
            PartContentTypes::default()
        };

        let mut usage = PartUsage::default();
        collect_fragment_usage(raw_part_body, &mut usage)?;
        if opts.break_kind == MergeBreakKind::Section {
            if let Some(ref sxml) = raw_part_sect {
                collect_fragment_usage(sxml, &mut usage)?;
            }
        }

        let part_doc_rels = if part_pkg.has_part("word/_rels/document.xml.rels") {
            parse_rels(&part_pkg.read_part_string("word/_rels/document.xml.rels")?)?
        } else {
            Vec::new()
        };

        // Pre-scan referenced headers, footers, footnotes, and endnotes so styles and
        // numbering used exclusively inside those parts are imported and remapped.
        let mut prefetched_hfs: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
        for rel in &part_doc_rels {
            if is_singleton_doc_rel(&rel.rel_type, &rel.target)
                || !usage.rids.contains(&rel.id)
                || rel
                    .target_mode
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                || (rel.rel_type != HEADER_REL_TYPE && rel.rel_type != FOOTER_REL_TYPE)
            {
                continue;
            }
            let resolved = resolve_rel_target("word/document.xml", &rel.target);
            if !prefetched_hfs.contains_key(&resolved) && part_pkg.has_part(&resolved) {
                let src_hf_xml =
                    strip_orphan_comment_markers(&part_pkg.read_part_string(&resolved)?)?;
                let mut hf_usage = PartUsage::default();
                collect_fragment_usage(&src_hf_xml, &mut hf_usage)?;
                usage.style_ids.extend(hf_usage.style_ids);
                usage.num_ids.extend(hf_usage.num_ids);
                usage.footnote_ids.extend(hf_usage.footnote_ids);
                usage.endnote_ids.extend(hf_usage.endnote_ids);
                prefetched_hfs.insert(resolved, (src_hf_xml, hf_usage.rids));
            }
        }

        let selected_footnotes =
            collect_selected_notes(*part_pkg, NoteKind::Footnote, &usage.footnote_ids)?;
        if let Some(ref notes) = selected_footnotes {
            usage.style_ids.extend(notes.style_ids.iter().cloned());
            usage.num_ids.extend(notes.num_ids.iter().copied());
        }
        let selected_endnotes =
            collect_selected_notes(*part_pkg, NoteKind::Endnote, &usage.endnote_ids)?;
        if let Some(ref notes) = selected_endnotes {
            usage.style_ids.extend(notes.style_ids.iter().cloned());
            usage.num_ids.extend(notes.num_ids.iter().copied());
        }

        // 1. Copy & remap numbering referenced by part_body / part_styles / headers / footers / notes.
        let mut num_id_map: HashMap<u64, u64> = HashMap::new();
        let mut part_abs_list = Vec::new();
        let mut part_num_list = Vec::new();
        let mut part_num_xml_opt: Option<String> = None;
        if part_pkg.has_part("word/numbering.xml") {
            let p_num_xml = part_pkg.read_part_string("word/numbering.xml")?;
            let (abs_list, num_list) = parse_numbering_parts(&p_num_xml)?;
            part_abs_list = abs_list;
            part_num_list = num_list;
            part_num_xml_opt = Some(p_num_xml);
        }

        // Collect styles referenced by already-used numbering definitions (including <w:lvlOverride>).
        let mut scanned_num_ids: BTreeSet<u64> = BTreeSet::new();
        {
            let abs_by_id: HashMap<u64, &NumberingAbstract> =
                part_abs_list.iter().map(|a| (a.id, a)).collect();
            for n in &part_num_list {
                if usage.num_ids.contains(&n.id) && scanned_num_ids.insert(n.id) {
                    collect_fragment_usage(&n.raw_xml, &mut usage)?;
                    if let Some(abs_id) = n.abstract_id {
                        if let Some(abs_def) = abs_by_id.get(&abs_id) {
                            collect_fragment_usage(&abs_def.raw_xml, &mut usage)?;
                        }
                    }
                }
            }
        }

        // 2. Analyze styles.xml (collect referenced styleId -> style definitions + transitive deps).
        let mut style_id_map: HashMap<String, String> = HashMap::new();
        let mut styles_to_import: Vec<(StyleEntry, Option<String>, Option<String>)> = Vec::new();
        let mut styles_remapped = 0usize;
        let mut part_styles_xml_opt: Option<String> = None;
        if part_pkg.has_part("word/styles.xml") {
            let p_styles_xml = part_pkg.read_part_string("word/styles.xml")?;
            let part_styles = parse_styles_entries(&p_styles_xml)?;
            part_styles_xml_opt = Some(p_styles_xml);
            let part_style_map: HashMap<String, StyleEntry> = part_styles
                .iter()
                .cloned()
                .map(|s| (s.style_id.clone(), s))
                .collect();

            // Expand transitive dependencies (basedOn / next / link) and numbering style links
            // from used styles and newly imported styles ahead of collision remapping.
            let mut needed_ids: BTreeSet<String> = usage.style_ids.clone();
            for st in &part_styles {
                if !state.base_style_ids.contains(&st.style_id) {
                    needed_ids.insert(st.style_id.clone());
                }
            }
            let abs_by_id: HashMap<u64, &NumberingAbstract> =
                part_abs_list.iter().map(|a| (a.id, a)).collect();
            let num_by_id: HashMap<u64, &NumberingInstance> =
                part_num_list.iter().map(|n| (n.id, n)).collect();
            let mut queue: Vec<String> = needed_ids.iter().cloned().collect();
            let mut scanned_style_nums: BTreeSet<String> = BTreeSet::new();
            while let Some(sid) = queue.pop() {
                if let Some(entry) = part_style_map.get(&sid) {
                    for dep in &entry.refs {
                        if needed_ids.insert(dep.clone()) {
                            queue.push(dep.clone());
                        }
                    }
                    if scanned_style_nums.insert(sid) {
                        let mut su = PartUsage::default();
                        collect_fragment_usage(&entry.raw_xml, &mut su)?;
                        for nid in su.num_ids {
                            usage.num_ids.insert(nid);
                            if scanned_num_ids.insert(nid) {
                                if let Some(n) = num_by_id.get(&nid) {
                                    let mut nu = PartUsage::default();
                                    collect_fragment_usage(&n.raw_xml, &mut nu)?;
                                    if let Some(abs_id) = n.abstract_id {
                                        if let Some(abs_def) = abs_by_id.get(&abs_id) {
                                            collect_fragment_usage(&abs_def.raw_xml, &mut nu)?;
                                        }
                                    }
                                    for sref in nu.style_ids {
                                        if needed_ids.insert(sref.clone()) {
                                            queue.push(sref);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            for st in part_styles {
                if !needed_ids.contains(&st.style_id) {
                    continue;
                }
                if !state.base_style_ids.contains(&st.style_id) {
                    state.base_style_ids.insert(st.style_id.clone());
                    state.all_style_ids.insert(st.style_id.clone());
                    state
                        .base_style_raw
                        .insert(st.style_id.clone(), st.raw_xml.clone());
                    styles_to_import.push((st, None, None));
                } else if opts.preserve_styles {
                    let identical = state
                        .base_style_raw
                        .get(&st.style_id)
                        .is_some_and(|b| b == &st.raw_xml);
                    if !identical && needed_ids.contains(&st.style_id) {
                        let mut suffix_idx = part_idx + 1;
                        let (new_sid, suffix_lbl) = loop {
                            let cand = format!("{}_m{suffix_idx}", st.style_id);
                            if !state.all_style_ids.contains(&cand)
                                && !part_style_map.contains_key(&cand)
                            {
                                state.all_style_ids.insert(cand.clone());
                                break (cand, format!(" (m{suffix_idx})"));
                            }
                            suffix_idx += 1;
                        };
                        style_id_map.insert(st.style_id.clone(), new_sid.clone());
                        styles_remapped += 1;
                        styles_to_import.push((st, Some(new_sid), Some(suffix_lbl)));
                    }
                }
            }
        }

        // Now materialize referenced numbering instances + abstractNums into base_numbering_xml.
        let mut numbering_remapped = 0usize;
        if !usage.num_ids.is_empty() && !part_num_list.is_empty() {
            let abs_by_id: HashMap<u64, &NumberingAbstract> =
                part_abs_list.iter().map(|a| (a.id, a)).collect();
            let mut abs_id_map: HashMap<u64, u64> = HashMap::new();
            let mut new_abs_blocks = Vec::new();
            let mut new_num_blocks = Vec::new();

            for n in &part_num_list {
                if !usage.num_ids.contains(&n.id) {
                    continue;
                }
                let mapped_abs = if let Some(old_abs) = n.abstract_id {
                    if let Some(&existing) = abs_id_map.get(&old_abs) {
                        Some(existing)
                    } else if let Some(abs_def) = abs_by_id.get(&old_abs) {
                        state.max_abs_num_id += 1;
                        let new_abs = state.max_abs_num_id;
                        abs_id_map.insert(old_abs, new_abs);
                        new_abs_blocks.push(remap_abstract_num_xml(
                            &abs_def.raw_xml,
                            new_abs,
                            &style_id_map,
                        )?);
                        Some(new_abs)
                    } else {
                        Some(old_abs)
                    }
                } else {
                    None
                };

                state.max_num_id += 1;
                let new_num = state.max_num_id;
                num_id_map.insert(n.id, new_num);
                numbering_remapped += 1;
                new_num_blocks.push(remap_num_instance_xml(
                    &n.raw_xml,
                    new_num,
                    mapped_abs,
                    &style_id_map,
                )?);
            }

            if !new_num_blocks.is_empty() {
                let ct_open = ensure_open_root(&state.base_ct_xml, "Types")?;
                let (ct_out, _) = ensure_numbering_in_content_types(&ct_open)?;
                state.base_ct_xml = ct_out;
                let rels_open = ensure_open_root(&state.base_rels_xml, "Relationships")?;
                let (rels_out, rels_changed) = ensure_numbering_in_rels(&rels_open)?;
                if rels_changed {
                    state.base_rels_xml = rels_out;
                    state.max_rid = state
                        .max_rid
                        .max(max_rid_in_rels(&parse_rels(&state.base_rels_xml)?));
                }
                let mut num_xml = state.base_numbering_xml.clone().unwrap_or_else(|| {
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"></w:numbering>"#.to_string()
                });
                num_xml = ensure_open_root(&num_xml, "numbering")?;
                if let Some(ref p_num_xml) = part_num_xml_opt {
                    num_xml = sync_root_xmlns_for_tag(&num_xml, p_num_xml, "w:numbering")?;
                }
                if !new_abs_blocks.is_empty() {
                    let abs_insert = find_insert_before_tags(
                        &num_xml,
                        &["w:num", "w:numIdMacAtCleanup"],
                        "w:numbering",
                    )?;
                    let mut p = PatchSet::new();
                    p.insert_at(abs_insert, new_abs_blocks.concat());
                    num_xml = p.apply(&num_xml)?;
                }
                let num_insert =
                    find_insert_before_tags(&num_xml, &["w:numIdMacAtCleanup"], "w:numbering")?;
                let mut p = PatchSet::new();
                p.insert_at(num_insert, new_num_blocks.concat());
                state.base_numbering_xml = Some(p.apply(&num_xml)?);
            }
        }

        // Write imported/renamed styles into base_styles_xml.
        let mut styles_imported = 0usize;
        if !styles_to_import.is_empty() {
            let mut sxml = state.base_styles_xml.clone().unwrap_or_else(|| {
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"></w:styles>"#.to_string()
            });
            if let Some(ref p_styles_xml) = part_styles_xml_opt {
                sxml = sync_root_xmlns_for_tag(&sxml, p_styles_xml, "w:styles")?;
            }
            if state.base_styles_xml.is_none() {
                let (ct_out, _) = ensure_ct_override(
                    &state.base_ct_xml,
                    "/word/styles.xml",
                    STYLES_CONTENT_TYPE,
                )?;
                state.base_ct_xml = ct_out;
                state.base_rels_xml = ensure_styles_in_rels(&state.base_rels_xml)?;
                state.max_rid = state
                    .max_rid
                    .max(max_rid_in_rels(&parse_rels(&state.base_rels_xml)?));
            }
            let mut rendered_styles = Vec::with_capacity(styles_to_import.len());
            for (st, new_sid, suffix_lbl) in styles_to_import {
                let has_default = !st.style_type.is_empty()
                    && state.base_default_style_types.contains(&st.style_type);
                let strip_default = st.is_default && (has_default || new_sid.is_some());
                if st.is_default && !strip_default && !st.style_type.is_empty() {
                    state.base_default_style_types.insert(st.style_type.clone());
                }
                let display_sfx = if st.name.is_some() {
                    suffix_lbl.as_deref()
                } else {
                    None
                };
                rendered_styles.push(remap_style_xml(
                    &st.raw_xml,
                    new_sid.as_deref(),
                    display_sfx,
                    strip_default,
                    &style_id_map,
                    &num_id_map,
                )?);
                styles_imported += 1;
            }
            state.base_styles_xml = Some(insert_before_closing_tag(
                &sxml,
                "</w:styles>",
                &rendered_styles.concat(),
            )?);
        }

        // Pre-scan all bookmark collisions across all fragments of this part before rewriting any
        // hyperlinks or field instructions so forward and cross-part links remap reliably.
        let mut fragments_for_bm: Vec<&str> = Vec::new();
        fragments_for_bm.push(raw_part_body);
        if opts.break_kind == MergeBreakKind::Section {
            if let Some(ref sxml) = raw_part_sect {
                fragments_for_bm.push(sxml.as_str());
            }
        }
        for (hf_xml, _) in prefetched_hfs.values() {
            fragments_for_bm.push(hf_xml.as_str());
        }
        if let Some(ref notes) = selected_footnotes {
            for (_, note_xml) in &notes.entries {
                fragments_for_bm.push(note_xml.as_str());
            }
        }
        if let Some(ref notes) = selected_endnotes {
            for (_, note_xml) in &notes.entries {
                fragments_for_bm.push(note_xml.as_str());
            }
        }
        let bm_name_map = prescan_bookmark_names(&fragments_for_bm, &mut state)?;

        // Allocate remapped footnote/endnote IDs ahead of header/footer/body remapping.
        let mut footnote_id_map: HashMap<i64, i64> = HashMap::new();
        let mut notes_remapped = 0usize;
        if let Some(ref notes) = selected_footnotes {
            for (old_id, _) in &notes.entries {
                state.max_footnote_id += 1;
                footnote_id_map.insert(*old_id, state.max_footnote_id);
                notes_remapped += 1;
            }
        }
        let mut endnote_id_map: HashMap<i64, i64> = HashMap::new();
        if let Some(ref notes) = selected_endnotes {
            for (old_id, _) in &notes.entries {
                state.max_endnote_id += 1;
                endnote_id_map.insert(*old_id, state.max_endnote_id);
                notes_remapped += 1;
            }
        }

        // 3. Copy & remap document relationships, media, charts/diagrams, and referenced headers/footers.
        let mut rid_map: HashMap<String, String> = HashMap::new();
        let mut copied_parts: HashMap<String, String> = HashMap::new();
        let mut media_copied = 0usize;
        let mut rels_remapped = 0usize;
        if !part_doc_rels.is_empty() {
            let mut appended_rels = Vec::new();
            for rel in part_doc_rels {
                if is_singleton_doc_rel(&rel.rel_type, &rel.target) {
                    continue;
                }
                if !usage.rids.contains(&rel.id) {
                    continue;
                }
                if rel
                    .target_mode
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                {
                    state.max_rid += 1;
                    let new_rid = format!("rId{}", state.max_rid);
                    appended_rels.push(format!(
                        r#"<Relationship Id="{}" Type="{}" Target="{}" TargetMode="External"/>"#,
                        escape_xml_attr(&new_rid),
                        escape_xml_attr(&rel.rel_type),
                        escape_xml_attr(&rel.target),
                    ));
                    rid_map.insert(rel.id, new_rid);
                    rels_remapped += 1;
                    continue;
                }

                let resolved = resolve_rel_target("word/document.xml", &rel.target);
                if rel.rel_type == HEADER_REL_TYPE || rel.rel_type == FOOTER_REL_TYPE {
                    if let Some((src_hf_xml, hf_rids)) = prefetched_hfs.get(&resolved) {
                        let is_header = rel.rel_type == HEADER_REL_TYPE;
                        let (dest_part, rel_target) =
                            allocate_unique_hf_path(&mut state.existing_entries, is_header);

                        let src_hf_rels = rels_path_for_part(&resolved);
                        let mut hf_rid_map = HashMap::new();
                        if part_pkg.has_part(&src_hf_rels) && !hf_rids.is_empty() {
                            let (new_hf_rels_xml, mapped_rids, hf_media) =
                                copy_media_and_rels_for_xml_part(
                                    *part_pkg,
                                    base_pkg,
                                    &src_hf_rels,
                                    &resolved,
                                    &dest_part,
                                    hf_rids,
                                    &part_ct,
                                    &mut state.existing_entries,
                                    &mut state.base_ct_xml,
                                    &mut copied_parts,
                                )?;
                            media_copied += hf_media;
                            hf_rid_map = mapped_rids;
                            let dest_hf_rels = rels_path_for_part(&dest_part);
                            if !hf_rid_map.is_empty() {
                                base_pkg.set_part_string(&dest_hf_rels, &new_hf_rels_xml);
                            }
                        }

                        let (remapped_hf_xml, _) = remap_xml_fragment(
                            src_hf_xml,
                            &mut state,
                            &hf_rid_map,
                            &num_id_map,
                            &style_id_map,
                            &footnote_id_map,
                            &endnote_id_map,
                            &bm_name_map,
                            None,
                        )?;
                        base_pkg.set_part_string(&dest_part, &remapped_hf_xml);
                        let (ct_out, _) = ensure_ct_override(
                            &state.base_ct_xml,
                            &dest_part,
                            if is_header {
                                HEADER_CONTENT_TYPE
                            } else {
                                FOOTER_CONTENT_TYPE
                            },
                        )?;
                        state.base_ct_xml = ct_out;

                        state.max_rid += 1;
                        let new_rid = format!("rId{}", state.max_rid);
                        appended_rels.push(format!(
                            r#"<Relationship Id="{}" Type="{}" Target="{}"/>"#,
                            escape_xml_attr(&new_rid),
                            escape_xml_attr(&rel.rel_type),
                            escape_xml_attr(&rel_target),
                        ));
                        rid_map.insert(rel.id, new_rid);
                        rels_remapped += 1;
                    }
                } else if part_pkg.has_part(&resolved) {
                    let dest_part = copy_related_part_with_deps(
                        *part_pkg,
                        base_pkg,
                        &resolved,
                        &rel.rel_type,
                        &part_ct,
                        &mut state.existing_entries,
                        &mut state.base_ct_xml,
                        &mut copied_parts,
                        &mut media_copied,
                    )?;
                    let rel_target = relative_rel_target("word/document.xml", &dest_part);

                    state.max_rid += 1;
                    let new_rid = format!("rId{}", state.max_rid);
                    appended_rels.push(format!(
                        r#"<Relationship Id="{}" Type="{}" Target="{}"/>"#,
                        escape_xml_attr(&new_rid),
                        escape_xml_attr(&rel.rel_type),
                        escape_xml_attr(&rel_target),
                    ));
                    rid_map.insert(rel.id, new_rid);
                    rels_remapped += 1;
                }
            }
            if !appended_rels.is_empty() {
                state.base_rels_xml = append_rels_entries(&state.base_rels_xml, &appended_rels)?;
            }
        }

        // 4. Copy & remap referenced footnotes / endnotes using their own .rels maps.
        let note_maps = NoteRemapMaps {
            num_id_map: &num_id_map,
            style_id_map: &style_id_map,
            bm_name_map: &bm_name_map,
        };
        if let Some(ref notes) = selected_footnotes {
            materialize_merged_notes(
                *part_pkg,
                base_pkg,
                NoteKind::Footnote,
                notes,
                &footnote_id_map,
                &note_maps,
                &part_ct,
                &mut state,
                &mut copied_parts,
                &mut media_copied,
                &mut rels_remapped,
            )?;
        }
        if let Some(ref notes) = selected_endnotes {
            materialize_merged_notes(
                *part_pkg,
                base_pkg,
                NoteKind::Endnote,
                notes,
                &endnote_id_map,
                &note_maps,
                &part_ct,
                &mut state,
                &mut copied_parts,
                &mut media_copied,
                &mut rels_remapped,
            )?;
        }

        // 5. Remap all IDs inside raw_part_body in one clean PatchSet pass.
        let (remapped_body, remap_stats) = remap_xml_fragment(
            raw_part_body,
            &mut state,
            &rid_map,
            &num_id_map,
            &style_id_map,
            &footnote_id_map,
            &endnote_id_map,
            &bm_name_map,
            None,
        )?;
        let elem_count = count_top_level_elements(&remapped_body)?;

        // 6. Emit break separator (page / section / none) + remapped body.
        match opts.break_kind {
            MergeBreakKind::None => {}
            MergeBreakKind::Page => {
                if has_prior_content {
                    appended_chunks
                        .push(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#.to_string());
                }
            }
            MergeBreakKind::Section => {
                if has_prior_content {
                    let prev_sect = current_sect_pr.clone().unwrap_or_else(|| {
                        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#.to_string()
                    });
                    appended_chunks.push(format!("<w:p><w:pPr>{prev_sect}</w:pPr></w:p>"));
                }
                let next_sect_base = if let Some(ref sxml) = raw_part_sect {
                    let (remapped_sxml, _) = remap_xml_fragment(
                        sxml,
                        &mut state,
                        &rid_map,
                        &num_id_map,
                        &style_id_map,
                        &footnote_id_map,
                        &endnote_id_map,
                        &bm_name_map,
                        None,
                    )?;
                    remapped_sxml
                } else {
                    current_sect_pr.clone().unwrap_or_else(|| {
                        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#.to_string()
                    })
                };
                current_sect_pr = Some(if has_prior_content {
                    build_typed_sect_pr(&next_sect_base, Some("nextPage"))?
                } else {
                    next_sect_base
                });
            }
        }

        if !remapped_body.trim().is_empty() {
            has_prior_content = true;
        }
        appended_chunks.push(remapped_body);

        summaries.push(MergedPartSummary {
            part_index: part_idx,
            body_elements_appended: elem_count,
            rels_remapped,
            media_copied,
            numbering_remapped,
            bookmarks_remapped: remap_stats.bookmarks,
            doc_pr_remapped: remap_stats.doc_pr,
            styles_imported,
            styles_remapped,
            notes_remapped,
        });
    }

    // Splice all appended body chunks into base_doc_xml via PatchSet.
    let (_, final_close_start) = find_body_bounds(&base_doc_xml).ok_or_else(|| {
        ReviewError::Xml("missing <w:body>...</w:body> after xmlns sync".to_string())
    })?;
    let final_slots = find_body_section_slots(&base_doc_xml)?;
    let final_trailing_slot = final_slots.last().filter(|s| s.is_body_trailing).cloned();

    let combined_payload = appended_chunks.concat();
    let mut doc_patches = PatchSet::new();
    match (final_trailing_slot, opts.break_kind) {
        (Some(slot), MergeBreakKind::Section) => {
            let final_sect =
                current_sect_pr.unwrap_or_else(|| slot.span.slice(&base_doc_xml).to_string());
            doc_patches.replace(slot.span, format!("{combined_payload}{final_sect}"));
        }
        (Some(slot), _) => {
            doc_patches.insert_at(slot.span.start, combined_payload);
        }
        (None, MergeBreakKind::Section) => {
            let final_sect = current_sect_pr.unwrap_or_default();
            doc_patches.insert_at(final_close_start, format!("{combined_payload}{final_sect}"));
        }
        (None, _) => {
            doc_patches.insert_at(final_close_start, combined_payload);
        }
    }
    let final_doc_xml = doc_patches.apply(&base_doc_xml)?;

    // Write back modified XML parts on base_pkg (untouched base media remains untouched).
    base_pkg.set_part_string("word/document.xml", &final_doc_xml);
    base_pkg.set_part_string("[Content_Types].xml", &state.base_ct_xml);
    base_pkg.set_part_string("word/_rels/document.xml.rels", &state.base_rels_xml);
    if let Some(ref sxml) = state.base_styles_xml {
        base_pkg.set_part_string("word/styles.xml", sxml);
    }
    if let Some(ref nxml) = state.base_numbering_xml {
        base_pkg.set_part_string("word/numbering.xml", nxml);
    }
    if let Some(ref fxml) = state.base_footnotes_xml {
        base_pkg.set_part_string("word/footnotes.xml", fxml);
    }
    if state.base_footnotes_rels_dirty {
        if let Some(ref fn_rels) = state.base_footnotes_rels_xml {
            base_pkg.set_part_string("word/_rels/footnotes.xml.rels", fn_rels);
        }
    }
    if let Some(ref exml) = state.base_endnotes_xml {
        base_pkg.set_part_string("word/endnotes.xml", exml);
    }
    if state.base_endnotes_rels_dirty {
        if let Some(ref en_rels) = state.base_endnotes_rels_xml {
            base_pkg.set_part_string("word/_rels/endnotes.xml.rels", en_rels);
        }
    }

    let report = MergeReport {
        parts_merged: summaries.len(),
        break_kind: opts.break_kind.as_str().to_string(),
        preserve_styles: opts.preserve_styles,
        total_rels_remapped: summaries.iter().map(|s| s.rels_remapped).sum(),
        total_media_copied: summaries.iter().map(|s| s.media_copied).sum(),
        total_numbering_remapped: summaries.iter().map(|s| s.numbering_remapped).sum(),
        total_bookmarks_remapped: summaries.iter().map(|s| s.bookmarks_remapped).sum(),
        total_doc_pr_remapped: summaries.iter().map(|s| s.doc_pr_remapped).sum(),
        total_styles_imported: summaries.iter().map(|s| s.styles_imported).sum(),
        total_styles_remapped: summaries.iter().map(|s| s.styles_remapped).sum(),
        total_notes_remapped: summaries.iter().map(|s| s.notes_remapped).sum(),
        part_summaries: summaries,
    };
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::bookmarks::{list_bookmarks, validate_bookmarks};
    use crate::styles::list_styles;
    use wordx_span::DocumentIndex;

    struct MemPkg {
        parts: BTreeMap<String, Vec<u8>>,
        read_log: std::cell::RefCell<Vec<String>>,
    }

    impl MemPkg {
        fn new() -> Self {
            Self {
                parts: BTreeMap::new(),
                read_log: std::cell::RefCell::new(Vec::new()),
            }
        }
        fn with_str(mut self, name: &str, body: &str) -> Self {
            self.parts
                .insert(name.to_string(), body.as_bytes().to_vec());
            self
        }
        fn with_bytes(mut self, name: &str, data: Vec<u8>) -> Self {
            self.parts.insert(name.to_string(), data);
            self
        }
    }

    impl MergePackageRead for MemPkg {
        fn has_part(&self, name: &str) -> bool {
            self.parts.contains_key(name)
        }
        fn part_names(&self) -> Vec<String> {
            self.parts.keys().cloned().collect()
        }
        fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
            self.read_log.borrow_mut().push(name.to_string());
            let bytes = self
                .parts
                .get(name)
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))?;
            String::from_utf8(bytes.clone()).map_err(|e| ReviewError::Edit(e.to_string()))
        }
        fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
            self.read_log.borrow_mut().push(name.to_string());
            self.parts
                .get(name)
                .cloned()
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))
        }
    }

    impl MergePackageWrite for MemPkg {
        fn set_part_string(&mut self, name: &str, content: &str) {
            self.parts
                .insert(name.to_string(), content.as_bytes().to_vec());
        }
        fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
            self.parts.insert(name.to_string(), data);
        }
    }

    const CT_BASE: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/></Types>"#;

    #[test]
    fn merges_media_rels_numbering_bookmarks_docpr_styles_and_preserves_base_media_streaming() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:bookmarkStart w:id="0" w:name="sec_intro"/><w:r><w:t>Base Heading</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="BasePic"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let base_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#;
        let base_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:color w:val="0000FF"/></w:rPr></w:style></w:styles>"#;
        let base_num = r#"<?xml version="1.0" encoding="UTF-8"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>"#;

        let part_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:bookmarkStart w:id="0" w:name="sec_intro"/><w:r><w:t>Part Heading</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="AppendixOnly"/></w:pPr><w:r><w:drawing><wp:inline><wp:docPr id="1" name="PartPic"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See ref</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let part_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.jpg"/></Relationships>"#;
        let part_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:color w:val="FF0000"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="AppendixOnly"><w:name w:val="Appendix Only"/><w:rPr><w:i/></w:rPr></w:style></w:styles>"#;
        let part_num = r#"<?xml version="1.0" encoding="UTF-8"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>"#;
        let part_fn = r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote><w:footnote w:type="continuationSeparator" w:id="0"><w:p/></w:footnote><w:footnote w:id="1"><w:p><w:r><w:t>Part note</w:t></w:r></w:p></w:footnote></w:footnotes>"#;

        let mut base = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/_rels/document.xml.rels", base_rels)
            .with_str("word/styles.xml", base_styles)
            .with_str("word/numbering.xml", base_num)
            .with_bytes("word/media/image1.png", vec![1, 2, 3, 4]);

        let part = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part_doc)
            .with_str("word/_rels/document.xml.rels", part_rels)
            .with_str("word/styles.xml", part_styles)
            .with_str("word/numbering.xml", part_num)
            .with_str("word/footnotes.xml", part_fn)
            .with_bytes("word/media/image1.jpg", vec![9, 8, 7, 6]);

        let rep = merge_packages(
            &mut base,
            &[&part],
            &MergeOptions {
                break_kind: MergeBreakKind::Section,
                preserve_styles: true,
            },
        )
        .unwrap();

        assert_eq!(rep.parts_merged, 1);
        assert_eq!(rep.total_media_copied, 1);
        assert_eq!(rep.total_numbering_remapped, 1);
        assert_eq!(rep.total_bookmarks_remapped, 1);
        assert_eq!(rep.total_doc_pr_remapped, 1);
        assert_eq!(rep.total_styles_remapped, 1);
        assert_eq!(rep.total_notes_remapped, 1);

        // Verify base media was NEVER read during merge (passthrough streaming invariant).
        assert!(
            !base
                .read_log
                .borrow()
                .iter()
                .any(|p| p == "word/media/image1.png")
        );
        assert_eq!(
            base.read_part_bytes("word/media/image2.jpg").unwrap(),
            vec![9, 8, 7, 6]
        );

        let out_doc = String::from_utf8(base.parts["word/document.xml"].clone()).unwrap();
        assert!(DocumentIndex::parse(&out_doc).is_ok());
        assert!(out_doc.contains(r#"w:numId w:val="2""#));
        assert!(out_doc.contains(r#"wp:docPr id="2""#));
        assert!(out_doc.contains(r#"r:embed="rId4""#));
        let out_rels =
            String::from_utf8(base.parts["word/_rels/document.xml.rels"].clone()).unwrap();
        assert!(out_rels.contains(r#"Id="rId3""#));
        assert!(out_rels.contains(r#"Target="numbering.xml""#));
        assert!(out_rels.contains(r#"Id="rId4""#));
        assert!(out_rels.contains(r#"Target="media/image2.jpg""#));
        assert!(out_doc.contains(r#"w:pStyle w:val="Heading1_m1""#));
        assert!(out_doc.contains(r#"w:pStyle w:val="AppendixOnly""#));

        // Check bookmarks have unique IDs and deduplicated names.
        let bms = list_bookmarks(&out_doc, true).unwrap();
        assert_eq!(bms.len(), 2);
        assert_ne!(bms[0].id, bms[1].id);
        assert_ne!(bms[0].name, bms[1].name);
        assert!(validate_bookmarks(&out_doc).is_empty());

        // Check styles preserved & imported without duplicate w:default.
        let out_styles = String::from_utf8(base.parts["word/styles.xml"].clone()).unwrap();
        let style_defs = list_styles(&out_styles).unwrap();
        assert!(style_defs.iter().any(|s| s.style_id == "Heading1"));
        assert!(style_defs.iter().any(|s| s.style_id == "Heading1_m1"));
        assert!(style_defs.iter().any(|s| s.style_id == "AppendixOnly"));

        // Check numbering schema order (<w:abstractNum> before <w:num>).
        let out_num = String::from_utf8(base.parts["word/numbering.xml"].clone()).unwrap();
        assert!(out_num.rfind("</w:abstractNum>").unwrap() < out_num.find("<w:num ").unwrap());

        // Check section break preserved landscape section with strict CT_SectPr rank order (<w:type> before <w:pgSz>).
        let last_sect_pos = out_doc.rfind("<w:sectPr>").unwrap();
        let last_sect = &out_doc[last_sect_pos..];
        assert!(last_sect.contains(r#"<w:type w:val="nextPage"/>"#));
        assert!(last_sect.contains(r#"w:orient="landscape""#));
        assert!(last_sect.find("<w:type").unwrap() < last_sect.find("<w:pgSz").unwrap());
    }

    #[test]
    fn merges_multiple_parts_with_page_and_none_breaks_and_base_style_precedence() {
        let base_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>P0</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let part1_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>P1</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let part2_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>P2</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let base_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:color w:val="0000FF"/></w:rPr></w:style></w:styles>"#;
        let part1_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:color w:val="FF0000"/></w:rPr></w:style></w:styles>"#;

        let mut base_page = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/styles.xml", base_styles);
        let p1 = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part1_doc)
            .with_str("word/styles.xml", part1_styles);
        let p2 = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part2_doc);

        let rep_page = merge_packages(
            &mut base_page,
            &[&p1, &p2],
            &MergeOptions {
                break_kind: MergeBreakKind::Page,
                preserve_styles: false,
            },
        )
        .unwrap();
        assert_eq!(rep_page.parts_merged, 2);
        assert_eq!(rep_page.total_styles_remapped, 0);
        let doc_page = String::from_utf8(base_page.parts["word/document.xml"].clone()).unwrap();
        assert_eq!(doc_page.matches(r#"<w:br w:type="page"/>"#).count(), 2);
        let idx_page = DocumentIndex::parse(&doc_page).unwrap();
        let texts: Vec<&str> = idx_page
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(texts, vec!["P0", " ", "P1", " ", "P2"]);

        let mut base_none = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/styles.xml", base_styles);
        let rep_none = merge_packages(
            &mut base_none,
            &[&p1, &p2],
            &MergeOptions {
                break_kind: MergeBreakKind::None,
                preserve_styles: false,
            },
        )
        .unwrap();
        assert_eq!(rep_none.parts_merged, 2);
        let doc_none = String::from_utf8(base_none.parts["word/document.xml"].clone()).unwrap();
        assert!(!doc_none.contains(r#"<w:br w:type="page"/>"#));
        let idx_none = DocumentIndex::parse(&doc_none).unwrap();
        let texts_none: Vec<&str> = idx_none
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(texts_none, vec!["P0", "P1", "P2"]);
    }

    #[test]
    fn merges_charts_with_rels_embeddings_and_content_types_without_media_collision() {
        let ct_with_chart = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
            r#"<Default Extension="xml" ContentType="application/xml"/>"#,
            r#"<Default Extension="png" ContentType="image/png"/>"#,
            r#"<Default Extension="xlsx" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"/>"#,
            r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
            r#"<Override PartName="/word/charts/chart1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.chart+xml"/>"#,
            r#"<Override PartName="/word/charts/colors1.xml" ContentType="application/vnd.ms-office.chartcolorstyle+xml"/>"#,
            r#"</Types>"#,
        );

        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
            r#"<w:body><w:p><w:r><w:drawing><c:chart r:id="rId1"/></w:drawing></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        let base_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/></Relationships>"#;

        let part_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
            r#"<w:body><w:p><w:r><w:drawing><c:chart r:id="rId1"/></w:drawing></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        let part_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/></Relationships>"#;
        let part_chart = r#"<?xml version="1.0" encoding="UTF-8"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><c:externalData r:id="rId1"/></c:chartSpace>"#;
        let part_chart_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/Microsoft_Excel_Worksheet1.xlsx"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.microsoft.com/office/2014/relationships/chartColorStyle" Target="colors1.xml"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/chart_bg.png"/>"#,
            r#"</Relationships>"#,
        );

        let mut base = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/_rels/document.xml.rels", base_rels)
            .with_str("word/charts/chart1.xml", "<c:chartSpace/>")
            .with_bytes(
                "word/embeddings/Microsoft_Excel_Worksheet1.xlsx",
                vec![0x50, 0x4B, 1],
            );

        let part = MemPkg::new()
            .with_str("[Content_Types].xml", ct_with_chart)
            .with_str("word/document.xml", part_doc)
            .with_str("word/_rels/document.xml.rels", part_rels)
            .with_str("word/charts/chart1.xml", part_chart)
            .with_str("word/charts/_rels/chart1.xml.rels", part_chart_rels)
            .with_str("word/charts/colors1.xml", "<cs:colorStyle/>")
            .with_bytes(
                "word/embeddings/Microsoft_Excel_Worksheet1.xlsx",
                vec![0x50, 0x4B, 2],
            )
            .with_bytes("word/media/chart_bg.png", vec![0x89, 0x50, 0x4E, 0x47]);

        let rep = merge_packages(
            &mut base,
            &[&part],
            &MergeOptions {
                break_kind: MergeBreakKind::Page,
                preserve_styles: false,
            },
        )
        .unwrap();
        assert_eq!(rep.parts_merged, 1);
        assert_eq!(rep.total_media_copied, 1);

        // Chart XML must NOT be placed into word/media/imageN.xml.
        assert!(
            !base
                .parts
                .keys()
                .any(|k| k.ends_with(".xml") && k.starts_with("word/media/"))
        );
        assert!(base.has_part("word/charts/chart2.xml"));
        assert!(base.has_part("word/charts/_rels/chart2.xml.rels"));
        assert!(base.has_part("word/charts/colors1.xml"));
        assert!(base.has_part("word/embeddings/Microsoft_Excel_Worksheet2.xlsx"));
        assert!(base.has_part("word/media/image1.png"));

        let out_doc = String::from_utf8(base.parts["word/document.xml"].clone()).unwrap();
        assert!(out_doc.contains(r#"<c:chart r:id="rId2"/>"#));

        let out_doc_rels =
            String::from_utf8(base.parts["word/_rels/document.xml.rels"].clone()).unwrap();
        assert!(out_doc_rels.contains(r#"Id="rId2""#));
        assert!(out_doc_rels.contains(r#"Target="charts/chart2.xml""#));

        let out_chart_rels =
            String::from_utf8(base.parts["word/charts/_rels/chart2.xml.rels"].clone()).unwrap();
        assert!(
            out_chart_rels.contains(r#"Target="../embeddings/Microsoft_Excel_Worksheet2.xlsx""#)
        );
        assert!(out_chart_rels.contains(r#"Target="colors1.xml""#));
        assert!(out_chart_rels.contains(r#"Target="../media/image1.png""#));

        let out_ct = String::from_utf8(base.parts["[Content_Types].xml"].clone()).unwrap();
        assert!(out_ct.contains(r#"PartName="/word/charts/chart2.xml""#));
        assert!(out_ct.contains(r#"PartName="/word/charts/colors1.xml""#));
        assert!(out_ct.contains(r#"Extension="xlsx""#));
    }

    #[test]
    fn strips_orphan_comment_markers_from_merged_fragments_while_preserving_base_comments() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:commentRangeStart w:id="1"/><w:r><w:t>Base anchored</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let base_comments = r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="1" w:author="Base"><w:p><w:r><w:t>Keep base</w:t></w:r></w:p></w:comment></w:comments>"#;
        let base_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/></Relationships>"#;

        let part_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:commentRangeStart w:id="1"/><w:r><w:t>Part text </w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="1"/></w:r><w:r><w:t>mixed</w:t><w:commentReference w:id="99"/></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let part_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/></Relationships>"#;

        let mut base = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/_rels/document.xml.rels", base_rels)
            .with_str("word/comments.xml", base_comments);

        let part = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part_doc)
            .with_str("word/_rels/document.xml.rels", part_rels)
            .with_str("word/comments.xml", base_comments);

        merge_packages(
            &mut base,
            &[&part],
            &MergeOptions {
                break_kind: MergeBreakKind::None,
                preserve_styles: false,
            },
        )
        .unwrap();

        let out_doc = String::from_utf8(base.parts["word/document.xml"].clone()).unwrap();
        verify_well_formed_xml(&out_doc).unwrap();
        let idx = DocumentIndex::parse(&out_doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 2);
        assert_eq!(idx.paragraphs[0].final_text, "Base anchored");
        assert_eq!(idx.paragraphs[1].final_text, "Part text mixed");
        assert_eq!(idx.comment_refs.len(), 1);
        assert_eq!(idx.comment_refs[0].id, "1");
        assert!(!out_doc.contains(r#"w:id="99""#));
        assert_eq!(out_doc.matches(r#"<w:commentRangeStart"#).count(), 1);
        assert_eq!(out_doc.matches(r#"<w:commentRangeEnd"#).count(), 1);
        assert_eq!(out_doc.matches(r#"<w:commentReference"#).count(), 1);
    }

    #[test]
    fn merges_footnote_and_endnote_rels_and_media_preserving_base_rels() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:t>Base</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r><w:r><w:endnoteReference w:id="1"/></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        let base_fn = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote>"#,
            r#"<w:footnote w:type="continuationSeparator" w:id="0"><w:p/></w:footnote>"#,
            r#"<w:footnote w:id="1"><w:p><w:hyperlink r:id="rId1"><w:r><w:t>BaseFnLink</w:t></w:r></w:hyperlink></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        );
        let base_fn_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://base-fn.example" TargetMode="External"/></Relationships>"#;
        let base_en = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:endnote w:type="separator" w:id="-1"><w:p/></w:endnote>"#,
            r#"<w:endnote w:type="continuationSeparator" w:id="0"><w:p/></w:endnote>"#,
            r#"<w:endnote w:id="1"><w:p><w:r><w:t>BaseEn</w:t></w:r></w:p></w:endnote>"#,
            r#"</w:endnotes>"#,
        );
        let base_en_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#;
        let base_doc_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes" Target="endnotes.xml"/>"#,
            r#"</Relationships>"#,
        );

        let part_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body><w:p><w:hyperlink r:id="rId1"><w:r><w:t>DocLink</w:t></w:r></w:hyperlink><w:r><w:footnoteReference w:id="1"/></w:r><w:r><w:endnoteReference w:id="1"/></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        let part_doc_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://doc-only.example" TargetMode="External"/>"#,
            r#"</Relationships>"#,
        );
        let part_fn = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
            r#"<w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote>"#,
            r#"<w:footnote w:type="continuationSeparator" w:id="0"><w:p/></w:footnote>"#,
            r#"<w:footnote w:id="1"><w:p><w:hyperlink r:id="rId1"><w:r><w:t>PartFnLink</w:t></w:r></w:hyperlink><w:r><w:drawing><wp:inline><wp:docPr id="1" name="FnPic"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p></w:footnote>"#,
            r#"<w:footnote w:id="2"><w:p><w:hyperlink r:id="rId99"><w:r><w:t>UnusedFn</w:t></w:r></w:hyperlink></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        );
        let part_fn_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://part-fn.example" TargetMode="External"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.jpg"/>"#,
            r#"<Relationship Id="rId99" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://unused-fn.example" TargetMode="External"/>"#,
            r#"</Relationships>"#,
        );
        let part_en = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
            r#"<w:endnote w:type="separator" w:id="-1"><w:p/></w:endnote>"#,
            r#"<w:endnote w:type="continuationSeparator" w:id="0"><w:p/></w:endnote>"#,
            r#"<w:endnote w:id="1"><w:p><w:hyperlink r:id="rId1"><w:r><w:t>PartEnLink</w:t></w:r></w:hyperlink><w:r><w:drawing><wp:inline><wp:docPr id="1" name="EnPic"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p></w:endnote>"#,
            r#"</w:endnotes>"#,
        );
        let part_en_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://part-en.example" TargetMode="External"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/en_pic.png"/>"#,
            r#"</Relationships>"#,
        );

        let mut base = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/_rels/document.xml.rels", base_doc_rels)
            .with_str("word/footnotes.xml", base_fn)
            .with_str("word/_rels/footnotes.xml.rels", base_fn_rels)
            .with_str("word/endnotes.xml", base_en)
            .with_str("word/_rels/endnotes.xml.rels", base_en_rels)
            .with_bytes("word/media/image1.png", vec![1, 2, 3]);

        let part = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part_doc)
            .with_str("word/_rels/document.xml.rels", part_doc_rels)
            .with_str("word/footnotes.xml", part_fn)
            .with_str("word/_rels/footnotes.xml.rels", part_fn_rels)
            .with_str("word/endnotes.xml", part_en)
            .with_str("word/_rels/endnotes.xml.rels", part_en_rels)
            .with_bytes("word/media/image1.jpg", vec![4, 5, 6])
            .with_bytes("word/media/en_pic.png", vec![7, 8, 9]);

        let rep = merge_packages(&mut base, &[&part], &MergeOptions::default()).unwrap();
        assert_eq!(rep.total_media_copied, 2);
        assert_eq!(rep.total_notes_remapped, 2);

        let out_fn = String::from_utf8(base.parts["word/footnotes.xml"].clone()).unwrap();
        verify_well_formed_xml(&out_fn).unwrap();
        // Base footnote still points to rId1; copied footnote remapped to rId2 (external) & rId3 (jpg).
        assert!(out_fn.contains(r#"w:id="2""#));
        assert!(out_fn.contains(r#"<w:hyperlink r:id="rId2">"#));
        assert!(out_fn.contains(r#"<a:blip r:embed="rId3"/>"#));
        assert!(!out_fn.contains("UnusedFn"));

        let out_fn_rels =
            String::from_utf8(base.parts["word/_rels/footnotes.xml.rels"].clone()).unwrap();
        let parsed_fn_rels = parse_rels(&out_fn_rels).unwrap();
        assert_eq!(parsed_fn_rels.len(), 3);
        assert_eq!(parsed_fn_rels[0].id, "rId1");
        assert_eq!(parsed_fn_rels[0].target, "https://base-fn.example");
        assert_eq!(parsed_fn_rels[1].id, "rId2");
        assert_eq!(parsed_fn_rels[1].target, "https://part-fn.example");
        assert_eq!(parsed_fn_rels[2].id, "rId3");
        assert_eq!(parsed_fn_rels[2].target, "media/image2.jpg");
        assert!(!out_fn_rels.contains("unused-fn.example"));

        let out_en = String::from_utf8(base.parts["word/endnotes.xml"].clone()).unwrap();
        verify_well_formed_xml(&out_en).unwrap();
        assert!(out_en.contains(r#"w:id="2""#));
        assert!(out_en.contains(r#"<w:hyperlink r:id="rId2">"#));
        assert!(out_en.contains(r#"<a:blip r:embed="rId3"/>"#));

        let out_en_rels =
            String::from_utf8(base.parts["word/_rels/endnotes.xml.rels"].clone()).unwrap();
        let parsed_en_rels = parse_rels(&out_en_rels).unwrap();
        assert_eq!(parsed_en_rels.len(), 3);
        assert_eq!(parsed_en_rels[0].id, "rId1");
        assert_eq!(parsed_en_rels[0].target, "media/image1.png");
        assert_eq!(parsed_en_rels[1].id, "rId2");
        assert_eq!(parsed_en_rels[1].target, "https://part-en.example");
        assert_eq!(parsed_en_rels[2].id, "rId3");
        assert_eq!(parsed_en_rels[2].target, "media/image3.png");

        let out_ct = String::from_utf8(base.parts["[Content_Types].xml"].clone()).unwrap();
        assert!(out_ct.contains(r#"Extension="jpg""#));
    }

    #[test]
    fn remaps_forward_bookmark_hyperlinks_and_split_ref_pageref_noteref_hyperlink_fields() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:bookmarkStart w:id="0" w:name="sec1"/><w:r><w:t>Base Sec1</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="1" w:name="fn bm"/><w:r><w:t>Base FnBm</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let part_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:hyperlink w:anchor="sec1"><w:r><w:t>Jump forward</w:t></w:r></w:hyperlink></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">REF </w:instrText></w:r><w:r><w:instrText>sec</w:instrText></w:r><w:r><w:instrText>1</w:instrText></w:r><w:r><w:instrText xml:space="preserve"> \h</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF "sec1" \p </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>2</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> NOTEREF "fn </w:instrText></w:r><w:r><w:instrText>bm" \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> HYPERLINK \l "sec1" \o "sec1" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Go</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> HYPERLINK "sec1" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Ext</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="0" w:name="sec1"/><w:r><w:t>Part Sec1</w:t></w:r><w:bookmarkEnd w:id="0"/><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="1" w:name="fn bm"/><w:r><w:t>Part FnBm</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let part_fn = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote>"#,
            r#"<w:footnote w:type="continuationSeparator" w:id="0"><w:p/></w:footnote>"#,
            r#"<w:footnote w:id="1"><w:p><w:hyperlink w:anchor="sec1"><w:r><w:t>NoteLink</w:t></w:r></w:hyperlink></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        );

        let mut base = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc);
        let part = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part_doc)
            .with_str("word/footnotes.xml", part_fn);

        merge_packages(
            &mut base,
            &[&part],
            &MergeOptions {
                break_kind: MergeBreakKind::None,
                preserve_styles: false,
            },
        )
        .unwrap();

        let out_doc = String::from_utf8(base.parts["word/document.xml"].clone()).unwrap();
        verify_well_formed_xml(&out_doc).unwrap();
        assert!(validate_bookmarks(&out_doc).is_empty());

        // Forward hyperlink in document body & hyperlink inside footnote both point to sec1_m1.
        assert!(out_doc.contains(r#"<w:hyperlink w:anchor="sec1_m1">"#));
        assert!(out_doc.contains(r#"<w:bookmarkStart w:id="2" w:name="sec1_m1"/>"#));
        assert!(out_doc.contains(r#"<w:bookmarkStart w:id="3" w:name="fn bm_m1"/>"#));

        let out_fn = String::from_utf8(base.parts["word/footnotes.xml"].clone()).unwrap();
        assert!(out_fn.contains(r#"<w:hyperlink w:anchor="sec1_m1">"#));

        // Split REF, quoted PAGEREF, split quoted NOTEREF, and HYPERLINK \l all remapped.
        let idx = DocumentIndex::parse(&out_doc).unwrap();
        let instrs: Vec<&str> = idx.fields.iter().map(|f| f.instr_text.as_str()).collect();
        assert_eq!(
            instrs,
            vec![
                "REF sec1_m1 \\h",
                " PAGEREF \"sec1_m1\" \\p ",
                " NOTEREF \"fn bm_m1\" \\h ",
                " HYPERLINK \\l \"sec1_m1\" \\o \"sec1\" ",
                " HYPERLINK \"sec1\" ",
            ]
        );
    }

    #[test]
    fn imports_header_footer_note_exclusive_styles_and_numbering_with_newline_num_tag() {
        let base_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Base</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let base_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="SharedNoteStyle"><w:name w:val="Shared Note Style"/><w:rPr><w:color w:val="0000FF"/></w:rPr></w:style></w:styles>"#;
        // Format <w:num with a newline before attributes to verify XML-aware insertion.
        let base_num = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl></w:abstractNum>"#,
            "<w:num\n  w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num>",
            r#"</w:numbering>"#,
        );

        let part_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body><w:p><w:r><w:t>PartBody</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p><w:sectPr><w:headerReference w:type="default" r:id="rId1"/></w:sectPr></w:body></w:document>"#,
        );
        let part_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/></Relationships>"#;
        let part_hdr = r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:pPr><w:pStyle w:val="HdrOnly"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>HdrList</w:t></w:r></w:p></w:hdr>"#;
        let part_fn = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote>"#,
            r#"<w:footnote w:type="continuationSeparator" w:id="0"><w:p/></w:footnote>"#,
            r#"<w:footnote w:id="1"><w:p><w:pPr><w:pStyle w:val="SharedNoteStyle"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="3"/></w:numPr></w:pPr><w:r><w:t>NoteList</w:t></w:r></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        );
        let part_styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="SharedNoteStyle"><w:name w:val="Shared Note Style"/><w:rPr><w:color w:val="FF0000"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="HdrOnly"><w:name w:val="Hdr Only"/><w:rPr><w:b/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let part_num = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:abstractNum w:abstractNumId="10"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/></w:lvl></w:abstractNum>"#,
            r#"<w:abstractNum w:abstractNumId="11"><w:lvl w:ilvl="0"><w:numFmt w:val="lowerLetter"/></w:lvl></w:abstractNum>"#,
            r#"<w:num w:numId="2"><w:abstractNumId w:val="10"/></w:num>"#,
            r#"<w:num w:numId="3"><w:abstractNumId w:val="11"/></w:num>"#,
            r#"</w:numbering>"#,
        );

        let mut base = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", base_doc)
            .with_str("word/styles.xml", base_styles)
            .with_str("word/numbering.xml", base_num);
        let part = MemPkg::new()
            .with_str("[Content_Types].xml", CT_BASE)
            .with_str("word/document.xml", part_doc)
            .with_str("word/_rels/document.xml.rels", part_rels)
            .with_str("word/header1.xml", part_hdr)
            .with_str("word/footnotes.xml", part_fn)
            .with_str("word/styles.xml", part_styles)
            .with_str("word/numbering.xml", part_num);

        let rep = merge_packages(
            &mut base,
            &[&part],
            &MergeOptions {
                break_kind: MergeBreakKind::Section,
                preserve_styles: true,
            },
        )
        .unwrap();
        assert_eq!(rep.total_numbering_remapped, 2);
        assert_eq!(rep.total_styles_remapped, 1);

        let out_hdr = String::from_utf8(base.parts["word/header1.xml"].clone()).unwrap();
        assert!(out_hdr.contains(r#"w:pStyle w:val="HdrOnly""#));
        assert!(out_hdr.contains(r#"w:numId w:val="2""#));

        let out_fn = String::from_utf8(base.parts["word/footnotes.xml"].clone()).unwrap();
        assert!(out_fn.contains(r#"w:pStyle w:val="SharedNoteStyle_m1""#));
        assert!(out_fn.contains(r#"w:numId w:val="3""#));

        let out_styles = String::from_utf8(base.parts["word/styles.xml"].clone()).unwrap();
        let style_defs = list_styles(&out_styles).unwrap();
        assert!(style_defs.iter().any(|s| s.style_id == "HdrOnly"));
        assert!(
            style_defs
                .iter()
                .any(|s| s.style_id == "SharedNoteStyle_m1")
        );

        let out_num = String::from_utf8(base.parts["word/numbering.xml"].clone()).unwrap();
        verify_well_formed_xml(&out_num).unwrap();
        // All <w:abstractNum> elements must appear before the first <w:num (even with newline).
        let last_abs = out_num.rfind("</w:abstractNum>").unwrap();
        let first_num = out_num.find("<w:num\n").unwrap();
        assert!(last_abs < first_num);
        assert!(out_num.contains(r#"w:numId="2""#));
        assert!(out_num.contains(r#"w:numId="3""#));
    }
}
