use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, decode_attr_lossy, decode_attr_value,
    escape_xml_attr, extract_editable_clusters_with_context, extract_para_style_template,
    find_body_end_insert_offset, verify_well_formed_xml,
};

use crate::format::AlignKind;
use crate::{EditOptions, ReviewError, TrackChangeBuilder};

const EMU_PER_INCH: f64 = 914_400.0;
const EMU_PER_CM: f64 = 360_000.0;
const EMU_PER_PT: f64 = 12_700.0;
const DEFAULT_DPI: f64 = 96.0;
/// ~6.5 inches (standard printable text width on Letter/A4 with 1-inch margins).
#[cfg(test)]
const MAX_TEXTWIDTH_EMU: u64 = 5_943_600;
pub(crate) const IMAGE_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
    Svg,
}

impl ImageFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Svg => "svg",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Svg => "image/svg+xml",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width_px: u32,
    pub height_px: u32,
}

/// Extended image inspection metadata including PNG alpha transparency detection and vector status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageDimensionsMeta {
    pub format: ImageFormat,
    pub width_px: u32,
    pub height_px: u32,
    pub has_alpha: bool,
    pub is_vector: bool,
    pub color_type: Option<u8>,
    pub alpha_reason: Option<String>,
}

fn detect_unsupported_raster_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"II*\x00")
        || bytes.starts_with(b"MM\x00*")
        || bytes.starts_with(b"II+\x00")
        || bytes.starts_with(b"MM\x00+")
    {
        return Some("TIFF");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("WebP");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let box_len = (u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
            .min(bytes.len());
        let ftyp_slice = &bytes[8..box_len];
        for brand in [
            b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1",
            b"msf1",
        ] {
            if ftyp_slice.windows(4).any(|w| w == brand) {
                return Some("HEIC/HEIF");
            }
        }
    }
    None
}

fn parse_svg_length_px(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '+' || c == '-'))
        .unwrap_or(s.len());
    let num: f64 = s[..split].parse().ok()?;
    let unit = s[split..].trim().to_ascii_lowercase();
    let scale = match unit.as_str() {
        "" | "px" => 1.0,
        "in" => DEFAULT_DPI,
        "cm" => DEFAULT_DPI / 2.54,
        "mm" => DEFAULT_DPI / 25.4,
        "pt" => DEFAULT_DPI / 72.0,
        "pc" => 16.0,
        _ => return None,
    };
    Some(num * scale)
}

fn parse_svg_viewbox(raw: &str) -> Option<(f64, f64)> {
    let nums: Vec<f64> = raw
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|tok| !tok.is_empty())
        .filter_map(|tok| tok.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 {
        Some((nums[2], nums[3]))
    } else {
        None
    }
}

fn parse_svg_info(bytes: &[u8]) -> Result<Option<ImageInfo>, ReviewError> {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let Ok(text) = std::str::from_utf8(stripped) else {
        return Ok(None);
    };
    let trimmed = text.trim_start();
    if !trimmed.starts_with('<') || (!trimmed.contains("<svg") && !trimmed.contains(":svg")) {
        return Ok(None);
    }

    let mut reader = Reader::from_str(text);
    let mut svg_info: Option<ImageInfo> = None;
    let mut saw_root = false;
    let mut depth: usize = 0;
    let mut root_closed = false;
    loop {
        match reader.read_event() {
            Ok(Event::DocType(_)) => {
                return Err(ReviewError::Edit(
                    "SVG DOCTYPE/DTD declarations are not allowed".into(),
                ));
            }
            Ok(ev @ (Event::Start(_) | Event::Empty(_))) => {
                let (e, is_empty) = match &ev {
                    Event::Start(e) => (e, false),
                    Event::Empty(e) => (e, true),
                    _ => unreachable!(),
                };
                if root_closed {
                    return Err(ReviewError::Xml(
                        "invalid SVG XML: unexpected trailing element after root <svg>".into(),
                    ));
                }
                let local_name = e.local_name();
                let local = local_name.as_ref();
                if local.eq_ignore_ascii_case("script") {
                    return Err(ReviewError::Edit(
                        "SVG <script> elements are not allowed".into(),
                    ));
                }
                if local.eq_ignore_ascii_case("foreignObject") {
                    return Err(ReviewError::Edit(
                        "SVG <foreignObject> elements are not allowed".into(),
                    ));
                }
                let is_root = !saw_root;
                saw_root = true;
                if is_root && local != "svg" {
                    return Ok(None);
                }
                let mut width_px = None;
                let mut height_px = None;
                let mut viewbox = None;
                for attr_res in e.attributes() {
                    let attr = attr_res
                        .map_err(|err| ReviewError::Xml(format!("invalid SVG attribute: {err}")))?;
                    let attr_local = attr.key.local_name();
                    let attr_name = attr_local.as_ref();
                    if attr_name.len() > 2 && attr_name[..2].eq_ignore_ascii_case("on") {
                        return Err(ReviewError::Edit(format!(
                            "SVG event-handler attribute '{attr_name}' is not allowed"
                        )));
                    }
                    if is_root {
                        match attr_name {
                            "width" => width_px = parse_svg_length_px(&attr.value),
                            "height" => height_px = parse_svg_length_px(&attr.value),
                            "viewBox" | "viewbox" => viewbox = parse_svg_viewbox(&attr.value),
                            _ => {}
                        }
                    }
                }
                if is_root {
                    let (w, h) = match (width_px, height_px, viewbox) {
                        (Some(w), Some(h), _) => (w, h),
                        (Some(w), None, Some((vw, vh))) if vw > 0.0 => (w, w * vh / vw),
                        (None, Some(h), Some((vw, vh))) if vh > 0.0 => (h * vw / vh, h),
                        (None, None, Some((vw, vh))) => (vw, vh),
                        (Some(w), None, None) => (w, w),
                        (None, Some(h), None) => (h, h),
                        (None, None, None) => (300.0, 150.0),
                        _ => (300.0, 150.0),
                    };
                    if w <= 0.0 || h <= 0.0 {
                        return Err(ReviewError::Edit("SVG image has zero dimension".into()));
                    }
                    svg_info = Some(ImageInfo {
                        format: ImageFormat::Svg,
                        width_px: w.round().max(1.0) as u32,
                        height_px: h.round().max(1.0) as u32,
                    });
                }
                if is_empty {
                    if depth == 0 {
                        root_closed = true;
                    }
                } else {
                    depth += 1;
                }
            }
            Ok(Event::End(_)) => {
                if depth == 0 {
                    return Err(ReviewError::Xml(
                        "invalid SVG XML: unexpected closing tag".into(),
                    ));
                }
                depth -= 1;
                if depth == 0 {
                    root_closed = true;
                }
            }
            Ok(Event::Text(ref t)) if root_closed => {
                if !t.as_ref().trim().is_empty() {
                    return Err(ReviewError::Xml(
                        "invalid SVG XML: unexpected trailing text after root <svg>".into(),
                    ));
                }
            }
            Ok(Event::CData(_)) if root_closed => {
                return Err(ReviewError::Xml(
                    "invalid SVG XML: unexpected trailing CDATA after root <svg>".into(),
                ));
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ReviewError::Xml(format!("invalid SVG XML: {e}")));
            }
            _ => {}
        }
    }
    if svg_info.is_some() {
        if depth != 0 || !root_closed {
            return Err(ReviewError::Xml(
                "invalid SVG XML: unclosed XML element".into(),
            ));
        }
        verify_well_formed_xml(text)
            .map_err(|e| ReviewError::Xml(format!("invalid SVG XML: {e}")))?;
    }
    Ok(svg_info)
}

/// Parses PNG, JPEG, or SVG dimensions in pure Rust without external image crates.
/// Returns a clear actionable error if given unsupported formats such as HEIC/HEIF, WebP, or TIFF.
pub fn read_image_info(bytes: &[u8]) -> Result<ImageInfo, ReviewError> {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let width_px = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height_px = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if width_px == 0 || height_px == 0 {
            return Err(ReviewError::Edit("PNG image has zero dimension".into()));
        }
        return Ok(ImageInfo {
            format: ImageFormat::Png,
            width_px,
            height_px,
        });
    }

    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut pos = 2usize;
        while pos < bytes.len() {
            while pos < bytes.len() && bytes[pos] != 0xFF {
                pos += 1;
            }
            while pos < bytes.len() && bytes[pos] == 0xFF {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            let marker = bytes[pos];
            pos += 1;

            // Standalone markers without a length field
            if marker == 0x00 || marker == 0x01 || marker == 0xD9 || (0xD0..=0xD8).contains(&marker)
            {
                if marker == 0xD9 {
                    break;
                }
                continue;
            }

            if pos + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            if seg_len < 2 || pos + seg_len > bytes.len() {
                break;
            }

            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof && seg_len >= 7 {
                let height_px = u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]) as u32;
                let width_px = u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]) as u32;
                if width_px == 0 || height_px == 0 {
                    return Err(ReviewError::Edit("JPEG image has zero dimension".into()));
                }
                return Ok(ImageInfo {
                    format: ImageFormat::Jpeg,
                    width_px,
                    height_px,
                });
            }

            pos += seg_len;
        }
    }

    if let Some(fmt) = detect_unsupported_raster_format(bytes) {
        return Err(ReviewError::Edit(format!(
            "unsupported image format '{fmt}': please convert the image to PNG, JPEG, or SVG before embedding in Word"
        )));
    }

    if let Some(svg_info) = parse_svg_info(bytes)? {
        return Ok(svg_info);
    }

    Err(ReviewError::Edit(
        "unsupported or corrupt image format (supported: PNG, JPEG, SVG)".into(),
    ))
}

fn inspect_png_alpha(bytes: &[u8]) -> (u8, bool, Option<String>) {
    let color_type = bytes[25];
    if color_type == 4 {
        return (
            color_type,
            true,
            Some("PNG grayscale+alpha (color_type=4)".to_string()),
        );
    }
    if color_type == 6 {
        return (
            color_type,
            true,
            Some("PNG RGBA alpha channel (color_type=6)".to_string()),
        );
    }
    // Scan pre-IDAT chunks for a tRNS transparency chunk (color types 0, 2, 3).
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        if ctype == b"tRNS" {
            return (
                color_type,
                true,
                Some("PNG tRNS transparency chunk".to_string()),
            );
        }
        if ctype == b"IDAT" || ctype == b"IEND" {
            break;
        }
        let Some(next) = pos.checked_add(12).and_then(|v| v.checked_add(len)) else {
            break;
        };
        if next > bytes.len() {
            break;
        }
        pos = next;
    }
    (color_type, false, None)
}

/// Pure-Rust PNG/JPEG/SVG header inspection returning dimensions, vector flag, and PNG alpha metadata.
pub fn inspect_image_dimensions(
    bytes: &[u8],
    ext_hint: Option<&str>,
) -> Result<ImageDimensionsMeta, ReviewError> {
    if bytes.len() >= 26 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let width_px = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height_px = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if width_px == 0 || height_px == 0 {
            return Err(ReviewError::Edit("PNG image has zero dimension".into()));
        }
        let (color_type, has_alpha, alpha_reason) = inspect_png_alpha(bytes);
        return Ok(ImageDimensionsMeta {
            format: ImageFormat::Png,
            width_px,
            height_px,
            has_alpha,
            is_vector: false,
            color_type: Some(color_type),
            alpha_reason,
        });
    }

    let info = read_image_info(bytes)?;
    let _ = ext_hint;
    Ok(ImageDimensionsMeta {
        format: info.format,
        width_px: info.width_px,
        height_px: info.height_px,
        has_alpha: false,
        is_vector: info.format == ImageFormat::Svg,
        color_type: None,
        alpha_reason: None,
    })
}

/// Audit thresholds controlling [`audit_figures_with_opts`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FigureAuditOptions {
    pub min_dpi: f64,
    pub require_opaque: bool,
}

impl Default for FigureAuditOptions {
    fn default() -> Self {
        Self {
            min_dpi: 300.0,
            require_opaque: false,
        }
    }
}

/// Extended audit thresholds controlling [`audit_figures_with_opts`], including accessibility
/// alt-text (`descr`) and printable-margin overflow checks.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FigureAuditExtendedOptions {
    pub min_dpi: f64,
    pub require_opaque: bool,
    pub require_alt_text: bool,
    pub check_margin_overflow: bool,
}

impl Default for FigureAuditExtendedOptions {
    fn default() -> Self {
        Self {
            min_dpi: 300.0,
            require_opaque: false,
            require_alt_text: true,
            check_margin_overflow: true,
        }
    }
}

impl From<&FigureAuditOptions> for FigureAuditExtendedOptions {
    fn from(opts: &FigureAuditOptions) -> Self {
        Self {
            min_dpi: opts.min_dpi,
            require_opaque: opts.require_opaque,
            require_alt_text: false,
            check_margin_overflow: true,
        }
    }
}

/// Source-file freshness status relative to `--source-dir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FigureSourceStatus {
    Fresh,
    Stale,
    Unmatched,
    NotChecked,
}

/// Candidate figure file discovered under `--source-dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMediaCandidate {
    pub redacted_path: String,
    pub file_name: String,
    pub stem: String,
    pub ext: String,
    pub sha256: String,
}

/// Single diagnostic issue raised during `wordx figure audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureAuditIssue {
    pub code: String,
    pub severity: String,
    pub message: String,
}

/// Per-figure audit details combining embedded media metrics and `--source-dir` SHA-256 staleness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigureAuditEntry {
    pub index: usize,
    pub para_index: usize,
    pub media_target: Option<String>,
    pub name: Option<String>,
    pub descr: Option<String>,
    pub format: Option<String>,
    pub is_vector: bool,
    pub width_px: Option<u32>,
    pub height_px: Option<u32>,
    pub has_alpha: bool,
    pub cx_emu: Option<u64>,
    pub cy_emu: Option<u64>,
    pub width_in: Option<f64>,
    pub height_in: Option<f64>,
    pub dpi_x: Option<f64>,
    pub dpi_y: Option<f64>,
    pub aspect_distortion_pct: Option<f64>,
    pub embedded_sha256: Option<String>,
    pub source_status: FigureSourceStatus,
    pub matched_source_path: Option<String>,
    pub matched_source_sha256: Option<String>,
    #[serde(default)]
    pub missing_alt_text: bool,
    #[serde(default)]
    pub margin_overflow: bool,
    #[serde(default)]
    pub actual_width_cm: Option<f64>,
    #[serde(default)]
    pub printable_width_cm: Option<f64>,
    pub issues: Vec<FigureAuditIssue>,
}

/// Aggregate report emitted by `wordx figure audit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigureAuditReport {
    pub total_figures: usize,
    pub min_dpi: f64,
    pub require_opaque: bool,
    pub source_dir: Option<String>,
    pub stale_count: usize,
    pub low_dpi_count: usize,
    pub alpha_count: usize,
    pub distortion_count: usize,
    #[serde(default)]
    pub missing_alt_text_count: usize,
    #[serde(default)]
    pub margin_overflow_count: usize,
    pub total_issues: usize,
    pub figures: Vec<FigureAuditEntry>,
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

fn normalize_figure_stem(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let no_ext = lower
        .rsplit_once('.')
        .filter(|(_, ext)| matches!(*ext, "png" | "jpg" | "jpeg" | "svg" | "webp"))
        .map(|(s, _)| s)
        .unwrap_or(&lower);
    let compact: String = no_ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if let Some(rest) = compact.strip_prefix("figure")
        && rest.chars().all(|c| c.is_ascii_digit())
        && !rest.is_empty()
    {
        return format!("fig{}", rest.trim_start_matches('0').max("0"));
    }
    if let Some(rest) = compact.strip_prefix("fig")
        && rest.chars().all(|c| c.is_ascii_digit())
        && !rest.is_empty()
    {
        return format!("fig{}", rest.trim_start_matches('0').max("0"));
    }
    compact
}

fn match_source_candidate<'a>(
    entry: &FigureEntry,
    embedded_sha256: &str,
    candidates: &'a [SourceMediaCandidate],
) -> (FigureSourceStatus, Option<&'a SourceMediaCandidate>) {
    if let Some(exact) = candidates.iter().find(|c| c.sha256 == embedded_sha256) {
        return (FigureSourceStatus::Fresh, Some(exact));
    }

    let media_base = entry
        .media_target
        .as_deref()
        .and_then(|t| t.rsplit('/').next())
        .unwrap_or("");
    let media_stem = media_base
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(media_base);
    let media_ext = media_base
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    if !media_base.is_empty() {
        if let Some(by_name) = candidates
            .iter()
            .find(|c| c.file_name.eq_ignore_ascii_case(media_base))
        {
            return (FigureSourceStatus::Stale, Some(by_name));
        }
        if let Some(by_stem) = candidates
            .iter()
            .find(|c| !c.stem.is_empty() && c.stem.eq_ignore_ascii_case(media_stem))
        {
            return (FigureSourceStatus::Stale, Some(by_stem));
        }
    }

    let mut label_stems = Vec::new();
    if !media_stem.is_empty() {
        label_stems.push(normalize_figure_stem(media_stem));
    }
    if let Some(ref name) = entry.name {
        let norm = normalize_figure_stem(name);
        if !norm.is_empty() {
            label_stems.push(norm);
        }
    }
    if let Some(ref descr) = entry.descr {
        let norm = normalize_figure_stem(descr);
        if !norm.is_empty() {
            label_stems.push(norm);
        }
    }

    for ls in &label_stems {
        if let Some(m) = candidates
            .iter()
            .find(|c| normalize_figure_stem(&c.stem) == *ls && c.ext == media_ext)
            .or_else(|| {
                candidates
                    .iter()
                    .find(|c| normalize_figure_stem(&c.stem) == *ls)
            })
        {
            return (FigureSourceStatus::Stale, Some(m));
        }
    }

    (FigureSourceStatus::Unmatched, None)
}

/// Audits all DrawingML figures in `doc_xml` with full accessibility (`descr`) and
/// printable-margin overflow diagnostics controlled by [`FigureAuditExtendedOptions`].
pub fn audit_figures_with_opts<R, B, H>(
    doc_xml: &str,
    rels_xml: Option<&str>,
    source_dir_redacted: Option<String>,
    source_candidates: Option<&[SourceMediaCandidate]>,
    opts: &FigureAuditExtendedOptions,
    mut read_media: R,
    mut sha256_fn: H,
) -> Result<FigureAuditReport, ReviewError>
where
    R: FnMut(&str) -> Option<B>,
    B: AsRef<[u8]>,
    H: FnMut(&[u8]) -> String,
{
    audit_figures_for_part_internal(
        "word/document.xml",
        doc_xml,
        rels_xml,
        None,
        source_dir_redacted,
        source_candidates,
        opts,
        &mut read_media,
        &mut sha256_fn,
    )
}

#[allow(clippy::too_many_arguments)]
fn audit_figures_for_part_internal<R, B, H>(
    part_name: &str,
    part_xml: &str,
    rels_xml: Option<&str>,
    fallback_textwidth_emu: Option<u64>,
    source_dir_redacted: Option<String>,
    source_candidates: Option<&[SourceMediaCandidate]>,
    opts: &FigureAuditExtendedOptions,
    read_media: &mut R,
    sha256_fn: &mut H,
) -> Result<FigureAuditReport, ReviewError>
where
    R: FnMut(&str) -> Option<B>,
    B: AsRef<[u8]>,
    H: FnMut(&[u8]) -> String,
{
    let figures = list_figures_for_part(part_name, part_xml, rels_xml)?;
    let has_local_sections = part_xml.contains("<w:sectPr");
    let mut entries = Vec::with_capacity(figures.len());
    let mut stale_count = 0usize;
    let mut low_dpi_count = 0usize;
    let mut alpha_count = 0usize;
    let mut distortion_count = 0usize;
    let mut missing_alt_text_count = 0usize;
    let mut margin_overflow_count = 0usize;
    let mut total_issues = 0usize;

    for fig in figures {
        let mut issues = Vec::new();
        let width_in = fig
            .cx_emu
            .filter(|&v| v > 0)
            .map(|v| v as f64 / EMU_PER_INCH);
        let height_in = fig
            .cy_emu
            .filter(|&v| v > 0)
            .map(|v| v as f64 / EMU_PER_INCH);
        let missing_alt_text = fig
            .descr
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty);
        if missing_alt_text {
            missing_alt_text_count += 1;
            if opts.require_alt_text {
                issues.push(FigureAuditIssue {
                    code: "FIGURE_MISSING_ALT_TEXT".to_string(),
                    severity: "warning".to_string(),
                    message:
                        "drawing is missing non-empty accessibility alt-text (wp:docPr/@descr)"
                            .to_string(),
                });
            }
        }

        let max_w_emu = if has_local_sections {
            section_textwidth_emu(part_xml, Some(fig.para_index))
        } else {
            fallback_textwidth_emu
                .unwrap_or_else(|| section_textwidth_emu(part_xml, Some(fig.para_index)))
        };
        let printable_width_cm = Some(round2(max_w_emu as f64 / EMU_PER_CM));
        let actual_width_cm = fig.cx_emu.map(|cx| round2(cx as f64 / EMU_PER_CM));
        let margin_overflow = fig.cx_emu.is_some_and(|cx| cx > max_w_emu);
        if margin_overflow {
            margin_overflow_count += 1;
            if opts.check_margin_overflow {
                let cx = fig.cx_emu.unwrap_or(0);
                let actual_cm = cx as f64 / EMU_PER_CM;
                let printable_cm = max_w_emu as f64 / EMU_PER_CM;
                issues.push(FigureAuditIssue {
                    code: "FIGURE_MARGIN_OVERFLOW".to_string(),
                    severity: "warning".to_string(),
                    message: format!(
                        "drawing width {actual_cm:.2} cm exceeds printable text width {printable_cm:.2} cm ({cx} > {max_w_emu} EMU)"
                    ),
                });
            }
        }

        let media_bytes = fig.media_target.as_deref().and_then(&mut *read_media);
        let mut format = None;
        let mut is_vector = false;
        let mut width_px = None;
        let mut height_px = None;
        let mut has_alpha = false;
        let mut dpi_x = None;
        let mut dpi_y = None;
        let mut aspect_distortion_pct = None;
        let mut embedded_sha256 = None;
        let mut source_status = if source_candidates.is_some() {
            FigureSourceStatus::Unmatched
        } else {
            FigureSourceStatus::NotChecked
        };
        let mut matched_source_path = None;
        let mut matched_source_sha256 = None;

        if let Some(ref media_buf) = media_bytes {
            let bytes = media_buf.as_ref();
            let hash = sha256_fn(bytes);
            embedded_sha256 = Some(hash.clone());

            let ext_hint = fig
                .media_target
                .as_deref()
                .and_then(|t| t.rsplit('.').next());
            match inspect_image_dimensions(bytes, ext_hint) {
                Ok(meta) => {
                    format = Some(meta.format.ext().to_string());
                    is_vector = meta.is_vector;
                    width_px = Some(meta.width_px);
                    height_px = Some(meta.height_px);
                    has_alpha = meta.has_alpha;

                    if has_alpha {
                        alpha_count += 1;
                        if opts.require_opaque {
                            let reason = meta
                                .alpha_reason
                                .as_deref()
                                .unwrap_or("PNG alpha transparency");
                            issues.push(FigureAuditIssue {
                                code: "FIG_PNG_ALPHA".to_string(),
                                severity: "warning".to_string(),
                                message: format!(
                                    "{reason} detected; flatten to opaque RGB for print consistency"
                                ),
                            });
                        }
                    }

                    if let (Some(win), Some(hin)) = (width_in, height_in) {
                        if !meta.is_vector {
                            let dx = meta.width_px as f64 / win;
                            let dy = meta.height_px as f64 / hin;
                            dpi_x = Some(round2(dx));
                            dpi_y = Some(round2(dy));
                            if dx < opts.min_dpi || dy < opts.min_dpi {
                                low_dpi_count += 1;
                                issues.push(FigureAuditIssue {
                                    code: "FIG_LOW_DPI".to_string(),
                                    severity: "warning".to_string(),
                                    message: format!(
                                        "effective DPI ({:.1}x{:.1}) is below minimum {:.0} DPI",
                                        dx, dy, opts.min_dpi
                                    ),
                                });
                            }
                        }

                        let img_ratio = meta.width_px as f64 / meta.height_px as f64;
                        let placed_ratio = win / hin;
                        if placed_ratio > 0.0 {
                            let rel_diff = ((img_ratio / placed_ratio) - 1.0).abs();
                            aspect_distortion_pct = Some(round2(rel_diff * 100.0));
                            if rel_diff > 0.03 {
                                distortion_count += 1;
                                issues.push(FigureAuditIssue {
                                    code: "FIG_ASPECT_DISTORTION".to_string(),
                                    severity: "warning".to_string(),
                                    message: format!(
                                        "aspect ratio distortion {:.1}% exceeds 3.0% threshold (native {:.3} vs placed {:.3})",
                                        rel_diff * 100.0,
                                        img_ratio,
                                        placed_ratio
                                    ),
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    issues.push(FigureAuditIssue {
                        code: "FIG_MEDIA_UNREADABLE".to_string(),
                        severity: "warning".to_string(),
                        message: format!("failed inspecting embedded media metadata: {e}"),
                    });
                }
            }

            if let Some(cands) = source_candidates {
                let (status, matched) = match_source_candidate(&fig, &hash, cands);
                source_status = status.clone();
                if let Some(c) = matched {
                    matched_source_path = Some(c.redacted_path.clone());
                    matched_source_sha256 = Some(c.sha256.clone());
                    if status == FigureSourceStatus::Stale {
                        stale_count += 1;
                        issues.push(FigureAuditIssue {
                            code: "FIG_STALE_SOURCE".to_string(),
                            severity: "warning".to_string(),
                            message: format!(
                                "embedded media differs from disk source '{}' (embedded={}, disk={})",
                                c.redacted_path, hash, c.sha256
                            ),
                        });
                    }
                }
            }
        } else if fig.media_target.is_some() {
            issues.push(FigureAuditIssue {
                code: "FIG_MISSING_MEDIA".to_string(),
                severity: "error".to_string(),
                message: format!(
                    "referenced media part {:?} is missing from the .docx archive",
                    fig.media_target
                ),
            });
        }

        total_issues += issues.len();
        entries.push(FigureAuditEntry {
            index: fig.index,
            para_index: fig.para_index,
            media_target: fig.media_target,
            name: fig.name,
            descr: fig.descr,
            format,
            is_vector,
            width_px,
            height_px,
            has_alpha,
            cx_emu: fig.cx_emu,
            cy_emu: fig.cy_emu,
            width_in: width_in.map(round2),
            height_in: height_in.map(round2),
            dpi_x,
            dpi_y,
            aspect_distortion_pct,
            embedded_sha256,
            source_status,
            matched_source_path,
            matched_source_sha256,
            missing_alt_text,
            margin_overflow,
            actual_width_cm,
            printable_width_cm,
            issues,
        });
    }

    Ok(FigureAuditReport {
        total_figures: entries.len(),
        min_dpi: opts.min_dpi,
        require_opaque: opts.require_opaque,
        source_dir: source_dir_redacted,
        stale_count,
        low_dpi_count,
        alpha_count,
        distortion_count,
        missing_alt_text_count,
        margin_overflow_count,
        total_issues,
        figures: entries,
    })
}

/// Text-wrapping mode for DrawingML figures (`<wp:inline>` vs. floating `<wp:anchor>`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FigureWrapMode {
    #[default]
    Inline,
    TopBottom,
    Square,
    Tight,
    Through,
    Behind,
    InFront,
}

impl FigureWrapMode {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "inline" => Ok(Self::Inline),
            "top-bottom" | "top_bottom" | "topandbottom" | "top-and-bottom" => Ok(Self::TopBottom),
            "square" => Ok(Self::Square),
            "tight" => Ok(Self::Tight),
            "through" => Ok(Self::Through),
            "behind" | "behind-text" | "behind_text" => Ok(Self::Behind),
            "in-front" | "in_front" | "infront" | "in-front-of-text" | "infrontoftext" => {
                Ok(Self::InFront)
            }
            other => Err(ReviewError::Edit(format!(
                "invalid wrap mode '{other}' (expected inline|top-bottom|square|tight|through|behind|in-front)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::TopBottom => "top-bottom",
            Self::Square => "square",
            Self::Tight => "tight",
            Self::Through => "through",
            Self::Behind => "behind",
            Self::InFront => "in-front",
        }
    }
}

/// Horizontal alignment for floating `<wp:anchor>` drawings (`relativeFrom="column"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FigureHAlign {
    Left,
    #[default]
    Center,
    Right,
}

impl FigureHAlign {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" => Ok(Self::Left),
            "center" | "centre" => Ok(Self::Center),
            "right" => Ok(Self::Right),
            other => Err(ReviewError::Edit(format!(
                "invalid horizontal alignment '{other}' (expected left|center|right)"
            ))),
        }
    }

    pub fn as_wp_align(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

/// Computes printable text width in EMUs for the `<w:sectPr>` enclosing `target_para_idx`
/// (`section_usable_width_twips * 635`, subtracting left, right, and gutter margins and
/// falling back to `DEFAULT_USABLE_WIDTH_TWIPS * 635` when absent).
pub fn section_textwidth_emu(doc_xml: &str, target_para_idx: Option<usize>) -> u64 {
    u64::from(crate::layout::section_usable_width_twips(
        doc_xml,
        target_para_idx,
    )) * 635
}

/// Computes target `(cx_emu, cy_emu)` preserving image aspect ratio, clamping automatic
/// widths to `max_width_emu`.
pub fn compute_target_emu_with_max_width(
    info: &ImageInfo,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    max_width_emu: u64,
) -> (u64, u64) {
    let aspect = info.width_px as f64 / info.height_px as f64;
    match (width_cm, height_cm) {
        (Some(w), Some(h)) => (
            (w * EMU_PER_CM).round().max(1.0) as u64,
            (h * EMU_PER_CM).round().max(1.0) as u64,
        ),
        (Some(w), None) => {
            let cx = (w * EMU_PER_CM).round().max(1.0);
            let cy = (cx / aspect).round().max(1.0);
            (cx as u64, cy as u64)
        }
        (None, Some(h)) => {
            let cy = (h * EMU_PER_CM).round().max(1.0);
            let cx = (cy * aspect).round().max(1.0);
            (cx as u64, cy as u64)
        }
        (None, None) => {
            let cap = max_width_emu.max(1) as f64;
            let mut cx = (info.width_px as f64 / DEFAULT_DPI) * EMU_PER_INCH;
            let mut cy = (info.height_px as f64 / DEFAULT_DPI) * EMU_PER_INCH;
            if cx > cap {
                let scale = cap / cx;
                cx = cap;
                cy *= scale;
            }
            (cx.round().max(1.0) as u64, cy.round().max(1.0) as u64)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtentSpan {
    pub span: ByteSpan,
    pub tag_name: String,
    pub cx: u64,
    pub cy: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureEntry {
    pub index: usize,
    pub para_index: usize,
    pub para_span: ByteSpan,
    pub drawing_span: ByteSpan,
    pub blip_rid: Option<String>,
    pub media_target: Option<String>,
    pub name: Option<String>,
    pub descr: Option<String>,
    pub cx_emu: Option<u64>,
    pub cy_emu: Option<u64>,
    pub is_floating: bool,
    pub wrap_mode: Option<String>,
    #[serde(skip)]
    pub extent_spans: Vec<ExtentSpan>,
    #[serde(skip)]
    pub blip_span: Option<ByteSpan>,
}

fn normalize_archive_rel_path(part_name: &str, target: &str) -> String {
    if let Some(stripped) = target.strip_prefix('/') {
        return stripped.to_string();
    }
    let base_dir = part_name.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    if base_dir == "word" && target.starts_with("word/") {
        return target.to_string();
    }
    let mut parts: Vec<&str> = Vec::new();
    if !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() && seg != "." {
                parts.push(seg);
            }
        }
    }
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Parses a part's `.rels` XML (relative to `part_name`, e.g. `word/header1.xml`) into
/// `rId -> normalized archive path`.
pub fn resolve_part_image_rels(part_name: &str, rels_xml: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut reader = Reader::from_str(rels_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    let mut id = None;
                    let mut target = None;
                    let mut is_external = false;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "Id" => {
                                id = decode_attr_value(&attr)
                                    .ok()
                                    .map(|v| v.into_owned())
                                    .or_else(|| Some(attr.value.to_string()));
                            }
                            "Target" => {
                                target = decode_attr_value(&attr)
                                    .ok()
                                    .map(|v| v.into_owned())
                                    .or_else(|| Some(attr.value.to_string()));
                            }
                            "TargetMode" => {
                                let mode = decode_attr_value(&attr)
                                    .ok()
                                    .map(|v| v.into_owned())
                                    .unwrap_or_else(|| attr.value.to_string());
                                is_external = mode.trim().eq_ignore_ascii_case("External");
                            }
                            _ => {}
                        }
                    }
                    if !is_external && let (Some(rid), Some(t)) = (id, target) {
                        map.insert(rid, normalize_archive_rel_path(part_name, &t));
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

fn collect_skipped_outer_spans(xml: &str) -> Result<Vec<ByteSpan>, ReviewError> {
    if !xml.contains("Fallback") && !xml.contains("<w:del") && !xml.contains("<w:moveFrom") {
        return Ok(Vec::new());
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut skip_stack: Vec<(&'static str, usize)> = Vec::new();
    let mut spans = Vec::new();
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let kind = match e.name().as_ref() {
                    "mc:Fallback" => Some("mc:Fallback"),
                    "w:del" => Some("w:del"),
                    "w:moveFrom" => Some("w:moveFrom"),
                    _ => None,
                };
                if let Some(k) = kind {
                    skip_stack.push((k, ev_start));
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if let Some(&(k, s)) = skip_stack.last()
                    && qn.as_ref() == k
                {
                    skip_stack.pop();
                    if skip_stack.is_empty() {
                        spans.push(ByteSpan {
                            start: s,
                            end: ev_end,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(spans)
}

fn offset_in_spans(offset: usize, spans: &[ByteSpan]) -> bool {
    let idx = spans.partition_point(|sp| sp.start <= offset);
    idx > 0 && offset < spans[idx - 1].end
}

/// Lists all non-fallback `<w:drawing>` figures in `part_xml` (resolving relationships against
/// `part_name`, such as `word/document.xml`, `word/header1.xml`, or `word/footer1.xml`).
pub fn list_figures_for_part(
    part_name: &str,
    part_xml: &str,
    rels_xml: Option<&str>,
) -> Result<Vec<FigureEntry>, ReviewError> {
    let index = DocumentIndex::parse(part_xml)?;
    let outer_skips = collect_skipped_outer_spans(part_xml)?;
    let rels_map = rels_xml
        .map(|r| resolve_part_image_rels(part_name, r))
        .unwrap_or_default();
    let mut figures = Vec::new();

    for (para_idx, para) in index.paragraphs.iter().enumerate() {
        if !outer_skips.is_empty() && offset_in_spans(para.span.start, &outer_skips) {
            continue;
        }
        let p_xml = para.span.slice(part_xml);
        let mut reader = Reader::from_str(p_xml);
        reader.config_mut().trim_text(false);

        let mut fallback_depth = 0usize;
        let mut del_depth = 0usize;
        let mut txbx_depth = 0usize;
        let mut drawing_depth = 0usize;
        let mut drawing_start = 0usize;
        let mut blip_rid: Option<String> = None;
        let mut seen_doc_pr = false;
        let mut doc_pr_name: Option<String> = None;
        let mut doc_pr_descr: Option<String> = None;
        let mut primary_cx: Option<u64> = None;
        let mut primary_cy: Option<u64> = None;
        let mut is_floating = false;
        let mut anchor_behind_doc = false;
        let mut wrap_mode: Option<String> = None;
        let mut blip_depth = 0usize;
        let mut blip_start = 0usize;
        let mut blip_span: Option<ByteSpan> = None;
        let mut extents: Vec<ExtentSpan> = Vec::new();

        loop {
            let ev_start = reader.buffer_position() as usize;
            let ev = reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?;
            let ev_end = reader.buffer_position() as usize;

            match ev {
                Event::Eof => break,
                Event::Start(ref e) if e.name().as_ref() == "mc:Fallback" => {
                    fallback_depth += 1;
                }
                Event::End(ref e) if e.name().as_ref() == "mc:Fallback" && fallback_depth > 0 => {
                    fallback_depth -= 1;
                }
                _ if fallback_depth > 0 => {}
                Event::Start(ref e) if matches!(e.name().as_ref(), "w:del" | "w:moveFrom") => {
                    del_depth += 1;
                }
                Event::End(ref e)
                    if matches!(e.name().as_ref(), "w:del" | "w:moveFrom") && del_depth > 0 =>
                {
                    del_depth -= 1;
                }
                _ if del_depth > 0 => {}
                Event::Start(ref e) if e.name().as_ref() == "w:txbxContent" => {
                    txbx_depth += 1;
                }
                Event::End(ref e) if e.name().as_ref() == "w:txbxContent" && txbx_depth > 0 => {
                    txbx_depth -= 1;
                }
                _ if txbx_depth > 0 => {}
                Event::Start(ref e) if e.name().as_ref() == "w:drawing" => {
                    if drawing_depth == 0 {
                        drawing_start = ev_start;
                        blip_rid = None;
                        seen_doc_pr = false;
                        doc_pr_name = None;
                        doc_pr_descr = None;
                        primary_cx = None;
                        primary_cy = None;
                        is_floating = false;
                        anchor_behind_doc = false;
                        wrap_mode = None;
                        blip_depth = 0;
                        blip_start = 0;
                        blip_span = None;
                        extents.clear();
                    }
                    drawing_depth += 1;
                }
                Event::End(ref e) if e.name().as_ref() == "w:drawing" && drawing_depth > 0 => {
                    drawing_depth -= 1;
                    if drawing_depth == 0 {
                        let media_target = blip_rid.as_ref().and_then(|r| rels_map.get(r).cloned());
                        figures.push(FigureEntry {
                            index: figures.len(),
                            para_index: para_idx,
                            para_span: para.span,
                            drawing_span: ByteSpan {
                                start: para.span.start + drawing_start,
                                end: para.span.start + ev_end,
                            },
                            blip_rid: blip_rid.take(),
                            media_target,
                            name: doc_pr_name.take(),
                            descr: doc_pr_descr.take(),
                            cx_emu: primary_cx.take(),
                            cy_emu: primary_cy.take(),
                            is_floating,
                            wrap_mode: wrap_mode.take(),
                            extent_spans: std::mem::take(&mut extents),
                            blip_span: blip_span.take(),
                        });
                    }
                }
                Event::End(ref e)
                    if drawing_depth > 0 && e.local_name().as_ref() == "blip" && blip_depth > 0 =>
                {
                    blip_depth -= 1;
                    if blip_depth == 0 && blip_span.is_none() {
                        blip_span = Some(ByteSpan {
                            start: para.span.start + blip_start,
                            end: para.span.start + ev_end,
                        });
                    }
                }
                Event::Start(ref e) | Event::Empty(ref e) if drawing_depth > 0 => {
                    let is_empty = matches!(ev, Event::Empty(_));
                    let qname_bytes = e.name();
                    let local = e.local_name();
                    if local.as_ref() == "anchor" {
                        is_floating = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "behindDoc" {
                                let t = attr.value.trim();
                                anchor_behind_doc = t == "1" || t == "true";
                            }
                        }
                    } else if local.as_ref() == "inline" && !is_floating && wrap_mode.is_none() {
                        wrap_mode = Some("inline".to_string());
                    } else if local.as_ref() == "wrapNone" && wrap_mode.is_none() {
                        wrap_mode = Some(if anchor_behind_doc {
                            "behind".to_string()
                        } else {
                            "in-front".to_string()
                        });
                    } else if local.as_ref() == "wrapSquare" && wrap_mode.is_none() {
                        wrap_mode = Some("square".to_string());
                    } else if local.as_ref() == "wrapTight" && wrap_mode.is_none() {
                        wrap_mode = Some("tight".to_string());
                    } else if local.as_ref() == "wrapThrough" && wrap_mode.is_none() {
                        wrap_mode = Some("through".to_string());
                    } else if local.as_ref() == "wrapTopAndBottom" && wrap_mode.is_none() {
                        wrap_mode = Some("top-bottom".to_string());
                    } else if local.as_ref() == "blip" {
                        if is_empty {
                            if blip_span.is_none() {
                                blip_span = Some(ByteSpan {
                                    start: para.span.start + ev_start,
                                    end: para.span.start + ev_end,
                                });
                            }
                        } else {
                            if blip_depth == 0 {
                                blip_start = ev_start;
                            }
                            blip_depth += 1;
                        }
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "r:embed" || attr.key.as_ref() == "embed" {
                                blip_rid = Some(attr.value.to_string());
                            }
                        }
                    } else if local.as_ref() == "docPr" && !seen_doc_pr {
                        seen_doc_pr = true;
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                "name" => {
                                    doc_pr_name = decode_attr_value(&attr)
                                        .ok()
                                        .map(|v| v.into_owned())
                                        .or_else(|| Some(attr.value.to_string()));
                                }
                                "descr" => {
                                    doc_pr_descr = decode_attr_value(&attr)
                                        .ok()
                                        .map(|v| v.into_owned())
                                        .or_else(|| Some(attr.value.to_string()));
                                }
                                _ => {}
                            }
                        }
                    } else if local.as_ref() == "extent" || local.as_ref() == "ext" {
                        let mut cx = None;
                        let mut cy = None;
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                "cx" => {
                                    cx = attr.value.parse::<u64>().ok();
                                }
                                "cy" => {
                                    cy = attr.value.parse::<u64>().ok();
                                }
                                _ => {}
                            }
                        }
                        if let (Some(w), Some(h)) = (cx, cy) {
                            if primary_cx.is_none() {
                                primary_cx = Some(w);
                                primary_cy = Some(h);
                            }
                            if matches!(qname_bytes.as_ref(), "wp:extent" | "a:ext") {
                                extents.push(ExtentSpan {
                                    span: ByteSpan {
                                        start: para.span.start + ev_start,
                                        end: para.span.start + ev_end,
                                    },
                                    tag_name: if qname_bytes.as_ref() == "wp:extent" {
                                        "wp:extent".to_string()
                                    } else {
                                        "a:ext".to_string()
                                    },
                                    cx: w,
                                    cy: h,
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(figures)
}

/// Lists all `<w:drawing>` figures in `word/document.xml` (outside `<mc:Fallback>`) alongside
/// their paragraph indices, `r:embed` relationship IDs, resolved media paths, and EMU dimensions.
pub fn list_figures(
    doc_xml: &str,
    rels_xml: Option<&str>,
) -> Result<Vec<FigureEntry>, ReviewError> {
    list_figures_for_part("word/document.xml", doc_xml, rels_xml)
}

/// Ensures `[Content_Types].xml` declares `<Default Extension="svg" ContentType="image/svg+xml"/>`.
pub fn ensure_svg_content_type(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    ensure_image_content_type(ct_xml, "svg", "image/svg+xml")
}

fn insert_into_opc_root(
    xml: &str,
    root_qname: &str,
    insert_pos: Option<usize>,
    root_empty_span: Option<ByteSpan>,
    root_close_pos: Option<usize>,
    tag: &str,
    missing_err: &str,
) -> Result<String, ReviewError> {
    let mut patches = PatchSet::new();
    if let Some(pos) = insert_pos {
        patches.insert_at(pos, tag);
    } else if let Some(empty_sp) = root_empty_span {
        let open = empty_sp.slice(xml).trim_end_matches("/>").trim_end();
        patches.replace(empty_sp, format!("{open}>{tag}</{root_qname}>"));
    } else if let Some(close_idx) = root_close_pos {
        patches.insert_at(close_idx, tag);
    } else {
        return Err(ReviewError::Xml(missing_err.to_string()));
    }
    let updated = patches.apply(xml)?;
    verify_well_formed_xml(&updated)?;
    Ok(updated)
}

/// Ensures `[Content_Types].xml` declares `<Default Extension="..." ContentType="..."/>`.
pub fn ensure_image_content_type(
    ct_xml: &str,
    ext: &str,
    content_type: &str,
) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut root_qname = String::from("Types");
    let mut first_override_pos: Option<usize> = None;
    let mut root_close_pos: Option<usize> = None;
    let mut root_empty_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_qname = e.name().as_ref().to_string();
                    if is_empty {
                        root_empty_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if e.local_name().as_ref() == "Default" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Extension"
                            && decode_attr_lossy(&attr).eq_ignore_ascii_case(ext)
                        {
                            return Ok((ct_xml.to_string(), false));
                        }
                    }
                } else if e.local_name().as_ref() == "Override" && first_override_pos.is_none() {
                    first_override_pos = Some(ev_start);
                }
                if !is_empty {
                    depth += 1;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_close_pos = Some(ev_start);
                }
            }
            _ => {}
        }
    }

    let child_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let tag = format!(
        r#"<{child_prefix}Default Extension="{}" ContentType="{}"/>"#,
        escape_xml_attr(ext),
        escape_xml_attr(content_type)
    );
    let updated = insert_into_opc_root(
        ct_xml,
        &root_qname,
        first_override_pos,
        root_empty_span,
        root_close_pos,
        &tag,
        "missing </Types> in [Content_Types].xml",
    )?;
    Ok((updated, true))
}

/// Allocates a new `rId` and appends an image relationship to `word/_rels/document.xml.rels`.
pub fn append_image_relationship(
    rels_xml: &str,
    media_rel_target: &str,
) -> Result<(String, String), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    let mut depth = 0usize;
    let mut root_qname = String::from("Relationships");
    let mut root_close_pos: Option<usize> = None;
    let mut root_empty_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                if depth == 0 && e.local_name().as_ref() == "Relationships" {
                    root_qname = e.name().as_ref().to_string();
                    if is_empty {
                        root_empty_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Id"
                            && let Some(num) = decode_attr_lossy(&attr)
                                .strip_prefix("rId")
                                .and_then(|s| s.parse().ok())
                        {
                            max_id = max_id.max(num);
                        }
                    }
                }
                if !is_empty {
                    depth += 1;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.local_name().as_ref() == "Relationships" {
                    root_close_pos = Some(ev_start);
                }
            }
            _ => {}
        }
    }

    let rid = format!("rId{}", max_id + 1);
    let child_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let rel_tag = format!(
        r#"<{child_prefix}Relationship Id="{}" Type="{IMAGE_REL_TYPE}" Target="{}"/>"#,
        escape_xml_attr(&rid),
        escape_xml_attr(media_rel_target)
    );
    let updated = insert_into_opc_root(
        rels_xml,
        &root_qname,
        None,
        root_empty_span,
        root_close_pos,
        &rel_tag,
        "missing </Relationships>",
    )?;
    Ok((updated, rid))
}

/// Computes the next available `word/media/imageN.{ext}` path and relative `media/imageN.{ext}` target.
pub fn next_media_paths(existing_entries: &[String], ext: &str) -> (String, String) {
    let mut max_num = 0usize;
    for name in existing_entries {
        if let Some(rest) = name.strip_prefix("word/media/image") {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>() {
                max_num = max_num.max(n);
            }
        }
    }
    let next = max_num + 1;
    (
        format!("word/media/image{next}.{ext}"),
        format!("media/image{next}.{ext}"),
    )
}

/// Computes the next unused drawing element ID across `<wp:docPr id="...">` and
/// `<pic:cNvPr id="...">` / `<wps:cNvPr id="...">` across one or more XML parts
/// (such as `word/document.xml`, headers, and footers) to prevent cross-part ID collisions.
pub fn next_doc_pr_id_across_parts(xml_parts: &[&str]) -> u64 {
    let mut max_id = 0u64;
    for part_xml in xml_parts {
        let mut reader = Reader::from_str(part_xml);
        loop {
            match reader.read_event() {
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                    if matches!(e.local_name().as_ref(), "docPr" | "cNvPr") {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "id"
                                && let Ok(id) = attr.value.parse::<u64>()
                                && u32::try_from(id).is_ok()
                            {
                                max_id = max_id.max(id);
                            }
                        }
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }
    max_id.saturating_add(1).max(1)
}

/// Allocates a pair of distinct positive `u32` drawing element IDs `(doc_pr_id, pic_cnvpr_id)`
/// guaranteed not to collide with any existing `docPr@id` or `cNvPr@id` across `xml_parts`.
pub fn next_drawing_ids_across_parts(xml_parts: &[&str]) -> (u32, u32) {
    let base = next_doc_pr_id_across_parts(xml_parts);
    let doc_id = u32::try_from(base).unwrap_or(1).max(1);
    let pic_id = doc_id.saturating_add(1);
    (doc_id, pic_id)
}

/// Computes the next unused `<wp:docPr id="...">` integer inside `document.xml`.
pub fn next_doc_pr_id(doc_xml: &str) -> u64 {
    next_doc_pr_id_across_parts(&[doc_xml])
}

/// Collects all existing `<wp:docPr>` and `<pic:cNvPr>` `name` attributes across `xml_parts`.
pub(crate) fn collect_drawing_names(xml_parts: &[&str]) -> HashSet<String> {
    let mut existing: HashSet<String> = HashSet::new();
    for part_xml in xml_parts {
        let mut reader = Reader::from_str(part_xml);
        loop {
            match reader.read_event() {
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                    if matches!(e.local_name().as_ref(), "docPr" | "cNvPr") {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == "name" {
                                let decoded = decode_attr_value(&attr)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| attr.value.to_string());
                                let name = decoded.trim();
                                if !name.is_empty() {
                                    existing.insert(name.to_string());
                                }
                            }
                        }
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }
    existing
}

/// Returns a unique drawing name across all existing `<wp:docPr>` and `<pic:cNvPr>`
/// elements in `xml_parts`, appending `_2`, `_3`, ... on collision (e.g., `plot` -> `plot_2`).
pub fn deduplicate_drawing_name(xml_parts: &[&str], requested_name: &str) -> String {
    let trimmed = requested_name.trim();
    let base = if trimmed.is_empty() {
        "Figure"
    } else {
        trimmed
    };

    let existing = collect_drawing_names(xml_parts);
    if !existing.contains(base) {
        return base.to_string();
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn build_svg_blip_xml(png_rid: Option<&str>, svg_rid: &str) -> String {
    let esc_svg_rid = escape_xml_attr(svg_rid);
    let base_rid = png_rid
        .map(escape_xml_attr)
        .unwrap_or_else(|| esc_svg_rid.clone());
    format!(
        r#"<a:blip r:embed="{base_rid}"><a:extLst><a:ext uri="{{96DAC541-7B7A-43D3-8B79-37D633B846F1}}"><asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="{esc_svg_rid}"/></a:ext></a:extLst></a:blip>"#
    )
}

fn anchor_wrap_xml(wrap: FigureWrapMode) -> &'static str {
    match wrap {
        FigureWrapMode::Inline => "",
        FigureWrapMode::TopBottom => "<wp:wrapTopAndBottom/>",
        FigureWrapMode::Square => r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        FigureWrapMode::Tight => {
            r#"<wp:wrapTight wrapText="bothSides"><wp:wrapPolygon edited="0"><wp:start x="0" y="0"/><wp:lineTo x="0" y="21600"/><wp:lineTo x="21600" y="21600"/><wp:lineTo x="21600" y="0"/><wp:lineTo x="0" y="0"/></wp:wrapPolygon></wp:wrapTight>"#
        }
        FigureWrapMode::Through => {
            r#"<wp:wrapThrough wrapText="bothSides"><wp:wrapPolygon edited="0"><wp:start x="0" y="0"/><wp:lineTo x="0" y="21600"/><wp:lineTo x="21600" y="21600"/><wp:lineTo x="21600" y="0"/><wp:lineTo x="0" y="0"/></wp:wrapPolygon></wp:wrapThrough>"#
        }
        FigureWrapMode::Behind | FigureWrapMode::InFront => "<wp:wrapNone/>",
    }
}

fn build_drawing_with_blip_xml(
    blip_xml: &str,
    cx_emu: u64,
    cy_emu: u64,
    doc_pr_id: u64,
    name: &str,
    descr: Option<&str>,
    wrap: FigureWrapMode,
    h_align: FigureHAlign,
) -> String {
    let descr_attr = descr
        .map(|d| format!(r#" descr="{}""#, escape_xml_attr(d)))
        .unwrap_or_default();
    let esc_name = escape_xml_attr(name);
    let inner_common = format!(
        r#"<wp:extent cx="{cx_emu}" cy="{cy_emu}"/><wp:effectExtent l="0" t="0" r="0" b="0"/>"#
    );
    let doc_id = doc_pr_id.max(1);
    let pic_id = doc_id.saturating_add(1);
    let doc_pr_and_graphic = format!(
        r#"<wp:docPr id="{doc_id}" name="{esc_name}"{descr_attr}/><wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{pic_id}" name="{esc_name}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill>{blip_xml}<a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx_emu}" cy="{cy_emu}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic>"#
    );

    let body_xml = match wrap {
        FigureWrapMode::Inline => {
            format!(
                r#"<wp:inline distT="0" distB="0" distL="0" distR="0">{inner_common}{doc_pr_and_graphic}</wp:inline>"#
            )
        }
        other => {
            let behind_doc = if matches!(other, FigureWrapMode::Behind) {
                "1"
            } else {
                "0"
            };
            let align = h_align.as_wp_align();
            let wrap_xml = anchor_wrap_xml(other);
            // ECMA-376 CT_Anchor strict child order:
            // simplePos -> positionH -> positionV -> extent -> effectExtent -> wrap* -> docPr -> cNvGraphicFramePr -> graphic
            format!(
                r#"<wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="251658240" behindDoc="{behind_doc}" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="column"><wp:align>{align}</wp:align></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>{inner_common}{wrap_xml}{doc_pr_and_graphic}</wp:anchor>"#
            )
        }
    };

    format!(
        r#"<w:drawing xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">{body_xml}</w:drawing>"#
    )
}

/// Builds a self-contained `<w:drawing ...>` XML block (`<wp:inline>` or floating `<wp:anchor>`)
/// with in-place namespace declarations (`xmlns:wp`, `xmlns:a`, `xmlns:pic`, `xmlns:r`).
#[allow(clippy::too_many_arguments)]
pub fn build_drawing_xml(
    rid: &str,
    cx_emu: u64,
    cy_emu: u64,
    doc_pr_id: u64,
    name: &str,
    descr: Option<&str>,
    wrap: FigureWrapMode,
    h_align: FigureHAlign,
) -> String {
    let esc_rid = escape_xml_attr(rid);
    let blip_xml = format!(r#"<a:blip r:embed="{esc_rid}"/>"#);
    build_drawing_with_blip_xml(
        &blip_xml, cx_emu, cy_emu, doc_pr_id, name, descr, wrap, h_align,
    )
}

/// Builds a self-contained `<w:drawing ...>` XML block (`<wp:inline>` or `<wp:anchor>`) for vector
/// SVG graphics with optional PNG fallback (`r:embed="{png_rid}"` + `<asvg:svgBlip r:embed="{svg_rid}"/>`).
#[allow(clippy::too_many_arguments)]
pub fn build_svg_drawing_xml_with_wrap(
    png_rid: Option<&str>,
    svg_rid: &str,
    cx_emu: u64,
    cy_emu: u64,
    doc_pr_id: u64,
    name: &str,
    descr: Option<&str>,
    wrap: FigureWrapMode,
    h_align: FigureHAlign,
) -> String {
    let blip_xml = build_svg_blip_xml(png_rid, svg_rid);
    build_drawing_with_blip_xml(
        &blip_xml, cx_emu, cy_emu, doc_pr_id, name, descr, wrap, h_align,
    )
}

fn find_blip_fill_src_rect_spans(drawing_xml: &str) -> Result<Vec<ByteSpan>, ReviewError> {
    let mut reader = Reader::from_str(drawing_xml);
    reader.config_mut().trim_text(false);

    let mut blip_fill_depth = 0usize;
    let mut src_rect_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut src_rect_start = 0usize;
    let mut spans = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == "w:txbxContent" => {
                txbx_depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == "w:txbxContent" && txbx_depth > 0 => {
                txbx_depth -= 1;
            }
            _ if txbx_depth > 0 => {}
            Event::Start(ref e) => {
                let local = e.local_name();
                if local.as_ref() == "blipFill" {
                    blip_fill_depth += 1;
                } else if blip_fill_depth > 0 && local.as_ref() == "srcRect" {
                    if src_rect_depth == 0 {
                        src_rect_start = ev_start;
                    }
                    src_rect_depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if blip_fill_depth > 0
                    && src_rect_depth == 0
                    && e.local_name().as_ref() == "srcRect"
                {
                    spans.push(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(ref e) => {
                let local = e.local_name();
                if src_rect_depth > 0 && local.as_ref() == "srcRect" {
                    src_rect_depth -= 1;
                    if src_rect_depth == 0 {
                        spans.push(ByteSpan {
                            start: src_rect_start,
                            end: ev_end,
                        });
                    }
                } else if blip_fill_depth > 0 && local.as_ref() == "blipFill" {
                    blip_fill_depth -= 1;
                }
            }
            _ => {}
        }
    }

    Ok(spans)
}

/// Replaces `<a:blip ...>` inside an existing figure via `PatchSet` while preserving `<wp:anchor>`
/// or `<wp:inline>` wrapper attributes, positioning, wrapping, and `<wp:docPr>`, and stripping
/// any stale `<a:srcRect .../>` crop element inside `<pic:blipFill>`.
pub fn replace_figure_media_in_drawing(
    doc_xml: &str,
    figure: &FigureEntry,
    new_rid: &str,
    is_svg: bool,
) -> Result<String, ReviewError> {
    let new_blip = if is_svg {
        build_svg_blip_xml(None, new_rid)
    } else {
        format!(r#"<a:blip r:embed="{}"/>"#, escape_xml_attr(new_rid))
    };

    let d_slice = figure.drawing_span.slice(doc_xml);
    let src_rect_rel_spans = find_blip_fill_src_rect_spans(d_slice)?;

    let mut patches = PatchSet::new();
    if let Some(blip_span) = figure.blip_span {
        patches.replace(blip_span, new_blip);
        for rel_sp in src_rect_rel_spans {
            let abs_sp = ByteSpan {
                start: figure.drawing_span.start + rel_sp.start,
                end: figure.drawing_span.start + rel_sp.end,
            };
            if abs_sp.end <= blip_span.start || abs_sp.start >= blip_span.end {
                patches.delete(abs_sp);
            }
        }
    } else if let Some(ref old_rid) = figure.blip_rid {
        let old_attr = format!(r#"r:embed="{}""#, escape_xml_attr(old_rid));
        let new_attr = format!(r#"r:embed="{}""#, escape_xml_attr(new_rid));
        if d_slice.contains(&old_attr) {
            let mut updated_drawing = d_slice.to_string();
            for rel_sp in src_rect_rel_spans.into_iter().rev() {
                updated_drawing.replace_range(rel_sp.start..rel_sp.end, "");
            }
            patches.replace(
                figure.drawing_span,
                updated_drawing.replacen(&old_attr, &new_attr, 1),
            );
        } else {
            return Ok(doc_xml.to_string());
        }
    } else {
        return Ok(doc_xml.to_string());
    }
    Ok(patches.apply(doc_xml)?)
}

/// Updates `<wp:extent>` and `<a:ext>` inside an existing figure span with new `(cx_emu, cy_emu)`.
pub fn patch_drawing_dimensions(
    doc_xml: &str,
    figure: &FigureEntry,
    cx_emu: u64,
    cy_emu: u64,
) -> Result<String, ReviewError> {
    if figure.extent_spans.is_empty() {
        return Ok(doc_xml.to_string());
    }
    let mut patches = PatchSet::new();
    for ext in &figure.extent_spans {
        let orig = ext.span.slice(doc_xml);
        let self_closing = orig.trim_end().ends_with("/>");
        let close = if self_closing { "/>" } else { ">" };
        let replacement = format!(r#"<{} cx="{cx_emu}" cy="{cy_emu}"{close}"#, ext.tag_name);
        patches.replace(ext.span, replacement);
    }
    Ok(patches.apply(doc_xml)?)
}

/// Selects a target DrawingML figure by 0-based index, relationship ID (`rId`),
/// or caption/label match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FigureSelector {
    Index(usize),
    Rid(String),
    Caption(String),
}

impl FigureSelector {
    /// Builds a [`FigureSelector`] from optional CLI/MCP selector arguments, ensuring
    /// exactly one selector is provided.
    pub fn from_args(
        idx: Option<usize>,
        rid: Option<&str>,
        caption: Option<&str>,
    ) -> Result<Self, ReviewError> {
        let mut chosen: Option<Self> = None;
        let mut count = 0usize;

        if let Some(i) = idx {
            chosen = Some(Self::Index(i));
            count += 1;
        }
        if let Some(r) = rid.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Rid(r.to_string()));
            count += 1;
        }
        if let Some(c) = caption.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Caption(c.to_string()));
            count += 1;
        }

        match (count, chosen) {
            (1, Some(sel)) => Ok(sel),
            (0, _) => Err(ReviewError::Edit(
                "must specify one figure selector: index, rId, or caption".into(),
            )),
            _ => Err(ReviewError::Edit(
                "specify only one figure selector (index, rId, or caption)".into(),
            )),
        }
    }
}

/// Specification for post-insert DrawingML figure property editing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FigurePropsUpdate {
    pub descr: Option<String>,
    pub title: Option<String>,
    pub width_cm: Option<f64>,
    pub width_pt: Option<f64>,
    pub width_in: Option<f64>,
    pub height_cm: Option<f64>,
    pub scale: Option<f64>,
    #[serde(default)]
    pub allow_overflow: bool,
    pub wrap: Option<FigureWrapMode>,
    pub h_align: Option<FigureHAlign>,
}

/// Structured report returned by [`patch_figure_properties`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigurePropsReport {
    pub figure_index: usize,
    pub para_index: usize,
    pub blip_rid: Option<String>,
    pub modified: bool,
    pub descr_updated: bool,
    pub title_updated: bool,
    pub resized: bool,
    pub clamped_to_margin: bool,
    pub wrap_updated: bool,
    pub align_updated: bool,
    pub cx_emu: Option<u64>,
    pub cy_emu: Option<u64>,
    pub wrap_mode: Option<String>,
    pub h_align: Option<String>,
    pub descr: Option<String>,
    pub title: Option<String>,
}

/// Single resized figure record returned by [`fix_figure_margin_overflows`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigureOverflowFixItem {
    pub figure_index: usize,
    pub para_index: usize,
    pub old_cx_emu: u64,
    pub old_cy_emu: u64,
    pub new_cx_emu: u64,
    pub new_cy_emu: u64,
    pub printable_width_emu: u64,
}

/// Aggregate report returned by [`fix_figure_margin_overflows`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigureOverflowFixReport {
    pub modified: bool,
    pub fixed_count: usize,
    pub items: Vec<FigureOverflowFixItem>,
}

struct DrawingLayoutInfo {
    container_span: ByteSpan,
    is_anchor: bool,
    dist_t: String,
    dist_b: String,
    dist_l: String,
    dist_r: String,
    relative_height: String,
    locked: String,
    layout_in_cell: String,
    allow_overlap: String,
    current_wrap: Option<FigureWrapMode>,
    current_h_align: Option<FigureHAlign>,
    simple_pos: Option<ByteSpan>,
    position_h: Option<ByteSpan>,
    position_v: Option<ByteSpan>,
    extent: Option<ByteSpan>,
    effect_extent: Option<ByteSpan>,
    doc_pr: Option<ByteSpan>,
    doc_pr_open: Option<ByteSpan>,
    doc_pr_descr: Option<String>,
    doc_pr_title: Option<String>,
    cnv_graphic_frame_pr: Option<ByteSpan>,
    graphic: Option<ByteSpan>,
    trailing_children: Vec<ByteSpan>,
    extent_spans: Vec<ExtentSpan>,
}

fn inspect_drawing_layout(drawing_xml: &str) -> Result<DrawingLayoutInfo, ReviewError> {
    let mut reader = Reader::from_str(drawing_xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut container_depth = 0usize;
    let mut container_start = 0usize;
    let mut container_span: Option<ByteSpan> = None;
    let mut is_anchor = false;
    let mut behind_doc = false;
    let mut dist_t = "0".to_string();
    let mut dist_b = "0".to_string();
    let mut dist_l = "0".to_string();
    let mut dist_r = "0".to_string();
    let mut relative_height = "251658240".to_string();
    let mut locked = "0".to_string();
    let mut layout_in_cell = "1".to_string();
    let mut allow_overlap = "1".to_string();

    let mut current_wrap: Option<FigureWrapMode> = None;
    let mut current_h_align: Option<FigureHAlign> = None;

    let mut simple_pos: Option<ByteSpan> = None;
    let mut position_h: Option<ByteSpan> = None;
    let mut position_v: Option<ByteSpan> = None;
    let mut extent: Option<ByteSpan> = None;
    let mut effect_extent: Option<ByteSpan> = None;
    let mut doc_pr: Option<ByteSpan> = None;
    let mut doc_pr_open: Option<ByteSpan> = None;
    let mut doc_pr_descr: Option<String> = None;
    let mut doc_pr_title: Option<String> = None;
    let mut cnv_graphic_frame_pr: Option<ByteSpan> = None;
    let mut graphic: Option<ByteSpan> = None;
    let mut trailing_children: Vec<ByteSpan> = Vec::new();
    let mut extent_spans: Vec<ExtentSpan> = Vec::new();

    let mut child_depth = 0usize;
    let mut child_start = 0usize;
    let mut child_local = String::new();
    let mut in_position_h = false;
    let mut in_wp_align = false;
    let mut wp_align_text = String::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == "mc:Fallback" && fallback_depth > 0 => {
                fallback_depth -= 1;
            }
            _ if fallback_depth > 0 => {}
            Event::Start(ref e) if e.name().as_ref() == "w:txbxContent" => {
                txbx_depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == "w:txbxContent" && txbx_depth > 0 => {
                txbx_depth -= 1;
            }
            _ if txbx_depth > 0 => {}
            Event::Start(ref e) => {
                let local = e.local_name();
                let local_str = local.as_ref();
                if container_depth == 0
                    && container_span.is_none()
                    && (local_str == "inline" || local_str == "anchor")
                {
                    container_depth = 1;
                    container_start = ev_start;
                    is_anchor = local_str == "anchor";
                    if !is_anchor {
                        current_wrap = Some(FigureWrapMode::Inline);
                    }
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        let v = decode_attr_value(&attr)
                            .ok()
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|| attr.value.to_string());
                        match k {
                            "distT" => dist_t = v,
                            "distB" => dist_b = v,
                            "distL" => dist_l = v,
                            "distR" => dist_r = v,
                            "behindDoc" => behind_doc = v.trim() == "1" || v.trim() == "true",
                            "relativeHeight" => relative_height = v,
                            "locked" => locked = v,
                            "layoutInCell" => layout_in_cell = v,
                            "allowOverlap" => allow_overlap = v,
                            _ => {}
                        }
                    }
                } else if container_depth > 0 {
                    container_depth += 1;
                    if child_depth == 0 {
                        child_start = ev_start;
                        child_local.clear();
                        child_local.push_str(local_str);
                        if local_str == "positionH" {
                            in_position_h = true;
                        } else if local_str == "docPr" {
                            doc_pr_open = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    "descr" => {
                                        doc_pr_descr = decode_attr_value(&attr)
                                            .ok()
                                            .map(|c| c.into_owned())
                                            .or_else(|| Some(attr.value.to_string()));
                                    }
                                    "title" => {
                                        doc_pr_title = decode_attr_value(&attr)
                                            .ok()
                                            .map(|c| c.into_owned())
                                            .or_else(|| Some(attr.value.to_string()));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    child_depth += 1;
                    if in_position_h && local_str == "align" {
                        in_wp_align = true;
                        wp_align_text.clear();
                    }
                    if matches!(e.name().as_ref(), "wp:extent" | "a:ext") {
                        let mut cx = None;
                        let mut cy = None;
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                "cx" => cx = attr.value.parse::<u64>().ok(),
                                "cy" => cy = attr.value.parse::<u64>().ok(),
                                _ => {}
                            }
                        }
                        if let (Some(w), Some(h)) = (cx, cy) {
                            extent_spans.push(ExtentSpan {
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                tag_name: e.name().as_ref().to_string(),
                                cx: w,
                                cy: h,
                            });
                        }
                    }
                    match local_str {
                        "wrapNone" if current_wrap.is_none() => {
                            current_wrap = Some(if behind_doc {
                                FigureWrapMode::Behind
                            } else {
                                FigureWrapMode::InFront
                            });
                        }
                        "wrapSquare" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::Square);
                        }
                        "wrapTight" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::Tight);
                        }
                        "wrapThrough" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::Through);
                        }
                        "wrapTopAndBottom" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::TopBottom);
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) if container_depth > 0 => {
                let local = e.local_name();
                let local_str = local.as_ref();
                let sp = ByteSpan {
                    start: ev_start,
                    end: ev_end,
                };
                if child_depth == 0 {
                    match local_str {
                        "simplePos" if simple_pos.is_none() => simple_pos = Some(sp),
                        "positionH" if position_h.is_none() => position_h = Some(sp),
                        "positionV" if position_v.is_none() => position_v = Some(sp),
                        "extent" if extent.is_none() => extent = Some(sp),
                        "effectExtent" if effect_extent.is_none() => effect_extent = Some(sp),
                        "docPr" if doc_pr.is_none() => {
                            doc_pr = Some(sp);
                            doc_pr_open = Some(sp);
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    "descr" => {
                                        doc_pr_descr = decode_attr_value(&attr)
                                            .ok()
                                            .map(|c| c.into_owned())
                                            .or_else(|| Some(attr.value.to_string()));
                                    }
                                    "title" => {
                                        doc_pr_title = decode_attr_value(&attr)
                                            .ok()
                                            .map(|c| c.into_owned())
                                            .or_else(|| Some(attr.value.to_string()));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "cNvGraphicFramePr" if cnv_graphic_frame_pr.is_none() => {
                            cnv_graphic_frame_pr = Some(sp);
                        }
                        "wrapNone" if current_wrap.is_none() => {
                            current_wrap = Some(if behind_doc {
                                FigureWrapMode::Behind
                            } else {
                                FigureWrapMode::InFront
                            });
                        }
                        "wrapSquare" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::Square);
                        }
                        "wrapTight" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::Tight);
                        }
                        "wrapThrough" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::Through);
                        }
                        "wrapTopAndBottom" if current_wrap.is_none() => {
                            current_wrap = Some(FigureWrapMode::TopBottom);
                        }
                        _ if graphic.is_some() => trailing_children.push(sp),
                        _ => {}
                    }
                }
                if matches!(e.name().as_ref(), "wp:extent" | "a:ext") {
                    let mut cx = None;
                    let mut cy = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "cx" => cx = attr.value.parse::<u64>().ok(),
                            "cy" => cy = attr.value.parse::<u64>().ok(),
                            _ => {}
                        }
                    }
                    if let (Some(w), Some(h)) = (cx, cy) {
                        extent_spans.push(ExtentSpan {
                            span: sp,
                            tag_name: e.name().as_ref().to_string(),
                            cx: w,
                            cy: h,
                        });
                    }
                }
            }
            Event::Text(ref t) if in_wp_align => {
                wp_align_text.push_str(t.as_ref());
            }
            Event::End(ref e) if container_depth > 0 => {
                let local = e.local_name();
                let local_str = local.as_ref();
                if in_wp_align && local_str == "align" {
                    in_wp_align = false;
                    current_h_align = FigureHAlign::parse(&wp_align_text).ok();
                }
                if child_depth > 0 {
                    child_depth -= 1;
                    if child_depth == 0 {
                        if in_position_h {
                            in_position_h = false;
                        }
                        let sp = ByteSpan {
                            start: child_start,
                            end: ev_end,
                        };
                        match child_local.as_str() {
                            "simplePos" if simple_pos.is_none() => simple_pos = Some(sp),
                            "positionH" if position_h.is_none() => position_h = Some(sp),
                            "positionV" if position_v.is_none() => position_v = Some(sp),
                            "extent" if extent.is_none() => extent = Some(sp),
                            "effectExtent" if effect_extent.is_none() => effect_extent = Some(sp),
                            "docPr" if doc_pr.is_none() => doc_pr = Some(sp),
                            "cNvGraphicFramePr" if cnv_graphic_frame_pr.is_none() => {
                                cnv_graphic_frame_pr = Some(sp);
                            }
                            "graphic" if graphic.is_none() => graphic = Some(sp),
                            _ if graphic.is_some() => trailing_children.push(sp),
                            _ => {}
                        }
                    }
                }
                container_depth -= 1;
                if container_depth == 0 && container_span.is_none() {
                    container_span = Some(ByteSpan {
                        start: container_start,
                        end: ev_end,
                    });
                }
            }
            _ => {}
        }
    }

    let container_span = container_span.ok_or_else(|| {
        ReviewError::Xml("missing <wp:inline> or <wp:anchor> container inside <w:drawing>".into())
    })?;

    Ok(DrawingLayoutInfo {
        container_span,
        is_anchor,
        dist_t,
        dist_b,
        dist_l,
        dist_r,
        relative_height,
        locked,
        layout_in_cell,
        allow_overlap,
        current_wrap,
        current_h_align,
        simple_pos,
        position_h,
        position_v,
        extent,
        effect_extent,
        doc_pr,
        doc_pr_open,
        doc_pr_descr,
        doc_pr_title,
        cnv_graphic_frame_pr,
        graphic,
        trailing_children,
        extent_spans,
    })
}

fn find_xml_attr_span(tag: &str, target_attr: &str) -> Option<(usize, usize)> {
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    if bytes.get(i) != Some(&b'<') {
        return None;
    }
    i += 1;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&quote) = bytes.get(i) else {
            break;
        };
        if quote != b'"' && quote != b'\'' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val_end = i + 1;
        if name == target_attr {
            return Some((name_start, val_end));
        }
        i = val_end;
    }
    None
}

fn drawing_contains_svg_rid(drawing_xml: &str, target_rid: &str) -> bool {
    let mut reader = Reader::from_str(drawing_xml);
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) if e.name().as_ref() == "mc:Fallback" => fallback_depth += 1,
            Ok(Event::End(ref e)) if e.name().as_ref() == "mc:Fallback" && fallback_depth > 0 => {
                fallback_depth -= 1
            }
            Ok(Event::Start(ref e)) if e.name().as_ref() == "w:txbxContent" => txbx_depth += 1,
            Ok(Event::End(ref e)) if e.name().as_ref() == "w:txbxContent" && txbx_depth > 0 => {
                txbx_depth -= 1
            }
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && txbx_depth == 0
                    && e.local_name().as_ref() == "svgBlip" =>
            {
                for attr in e.attributes().flatten() {
                    if (attr.key.as_ref() == "r:embed" || attr.key.as_ref() == "embed")
                        && attr.value.as_ref() == target_rid
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn label_prefix_match(candidate: &str, query: &str) -> bool {
    let cand_lower = candidate.trim().to_ascii_lowercase();
    let q_lower = query.trim().to_ascii_lowercase();
    if q_lower.is_empty() || !cand_lower.starts_with(&q_lower) {
        return false;
    }
    match cand_lower.as_bytes().get(q_lower.len()).copied() {
        None => true,
        Some(b) => !b.is_ascii_alphanumeric(),
    }
}

fn collect_figure_caption_candidates<'a>(
    index: &'a DocumentIndex,
    fig: &'a FigureEntry,
) -> Vec<&'a str> {
    let mut cands = Vec::new();
    if let Some(p) = index.paragraphs.get(fig.para_index) {
        let t = p.final_text.trim();
        if !t.is_empty() {
            cands.push(t);
        }
    }
    // Check up to 2 paragraphs after (skipping at most 1 blank spacer, stopping before next drawing)
    for offset in 1..=2 {
        let Some(p) = index.paragraphs.get(fig.para_index + offset) else {
            break;
        };
        if p.has_drawings {
            break;
        }
        let t = p.final_text.trim();
        if !t.is_empty() {
            cands.push(t);
            break;
        }
    }
    // Check up to 2 paragraphs before (for captions placed above figures)
    for offset in 1..=2 {
        if fig.para_index < offset {
            break;
        }
        let Some(p) = index.paragraphs.get(fig.para_index - offset) else {
            break;
        };
        if p.has_drawings {
            break;
        }
        let t = p.final_text.trim();
        if !t.is_empty() {
            cands.push(t);
            break;
        }
    }
    cands
}

/// Resolves a [`FigureSelector`] against `figures` and `doc_xml`.
pub fn resolve_figure<'a>(
    doc_xml: &str,
    figures: &'a [FigureEntry],
    selector: &FigureSelector,
) -> Result<&'a FigureEntry, ReviewError> {
    match selector {
        FigureSelector::Index(idx) => figures.get(*idx).ok_or_else(|| {
            ReviewError::Edit(format!(
                "figure index {idx} out of range (document contains {} figures)",
                figures.len()
            ))
        }),
        FigureSelector::Rid(rid) => {
            let target = rid.trim();
            let matches: Vec<&FigureEntry> = figures
                .iter()
                .filter(|f| {
                    f.blip_rid.as_deref() == Some(target)
                        || drawing_contains_svg_rid(f.drawing_span.slice(doc_xml), target)
                })
                .collect();
            match matches.len() {
                0 => Err(ReviewError::Edit(format!(
                    "no figure found referencing relationship ID '{target}'"
                ))),
                1 => Ok(matches[0]),
                n => {
                    let indices: Vec<usize> = matches.iter().map(|f| f.index).collect();
                    Err(ReviewError::Edit(format!(
                        "ambiguous relationship ID '{target}' matched {n} figures (indices {indices:?}); target by index instead"
                    )))
                }
            }
        }
        FigureSelector::Caption(label) => {
            let q = label.trim();
            if q.is_empty() {
                return Err(ReviewError::Edit("empty figure caption selector".into()));
            }
            let index = DocumentIndex::parse(doc_xml)?;
            let q_lower = q.to_ascii_lowercase();

            let mut exact_matches = Vec::new();
            let mut prefix_matches = Vec::new();
            let mut sub_matches = Vec::new();

            for fig in figures {
                let mut texts: Vec<&str> = Vec::new();
                if let Some(ref name) = fig.name
                    && !name.trim().is_empty()
                {
                    texts.push(name.trim());
                }
                if let Some(ref descr) = fig.descr
                    && !descr.trim().is_empty()
                {
                    texts.push(descr.trim());
                }
                texts.extend(collect_figure_caption_candidates(&index, fig));

                if texts.iter().any(|t| t.eq_ignore_ascii_case(q)) {
                    exact_matches.push(fig);
                } else if texts.iter().any(|t| label_prefix_match(t, q)) {
                    prefix_matches.push(fig);
                } else if texts
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&q_lower))
                {
                    sub_matches.push(fig);
                }
            }

            let chosen = if !exact_matches.is_empty() {
                exact_matches
            } else if !prefix_matches.is_empty() {
                prefix_matches
            } else {
                sub_matches
            };

            match chosen.len() {
                0 => Err(ReviewError::Edit(format!(
                    "no figure matched caption/label '{q}'"
                ))),
                1 => Ok(chosen[0]),
                n => {
                    let indices: Vec<usize> = chosen.iter().map(|f| f.index).collect();
                    Err(ReviewError::Edit(format!(
                        "ambiguous caption/label '{q}' matched {n} figures (indices {indices:?}); target by index instead"
                    )))
                }
            }
        }
    }
}

fn validate_positive_finite(name: &str, val: f64) -> Result<f64, ReviewError> {
    if !val.is_finite() || val <= 0.0 {
        return Err(ReviewError::Edit(format!(
            "{name} must be a positive finite number (got {val})"
        )));
    }
    Ok(val)
}

fn compute_resized_emu(
    cur_cx: Option<u64>,
    cur_cy: Option<u64>,
    spec: &FigurePropsUpdate,
    max_width_emu: u64,
) -> Result<(Option<(u64, u64)>, bool), ReviewError> {
    let width_count = usize::from(spec.width_cm.is_some())
        + usize::from(spec.width_pt.is_some())
        + usize::from(spec.width_in.is_some());
    if width_count > 1 {
        return Err(ReviewError::Edit(
            "specify at most one of width_cm, width_pt, or width_in".into(),
        ));
    }
    if spec.scale.is_some() && (width_count > 0 || spec.height_cm.is_some()) {
        return Err(ReviewError::Edit(
            "cannot combine scale with explicit width or height".into(),
        ));
    }

    let explicit_w_emu = if let Some(w) = spec.width_cm {
        Some(
            (validate_positive_finite("width_cm", w)? * EMU_PER_CM)
                .round()
                .max(1.0) as u64,
        )
    } else if let Some(w) = spec.width_pt {
        Some(
            (validate_positive_finite("width_pt", w)? * EMU_PER_PT)
                .round()
                .max(1.0) as u64,
        )
    } else if let Some(w) = spec.width_in {
        Some(
            (validate_positive_finite("width_in", w)? * EMU_PER_INCH)
                .round()
                .max(1.0) as u64,
        )
    } else {
        None
    };

    let explicit_h_emu = if let Some(h) = spec.height_cm {
        Some(
            (validate_positive_finite("height_cm", h)? * EMU_PER_CM)
                .round()
                .max(1.0) as u64,
        )
    } else {
        None
    };

    let mut target = match (explicit_w_emu, explicit_h_emu, spec.scale) {
        (None, None, None) => return Ok((None, false)),
        (Some(w), Some(h), None) => (w, h),
        (Some(w), None, None) => {
            let (cx, cy) = match (cur_cx, cur_cy) {
                (Some(cx), Some(cy)) if cx > 0 && cy > 0 => (cx, cy),
                _ => {
                    return Err(ReviewError::Edit(
                        "cannot compute aspect-preserving height without existing positive figure dimensions"
                            .into(),
                    ));
                }
            };
            let aspect = cx as f64 / cy as f64;
            let h = ((w as f64) / aspect).round().max(1.0) as u64;
            (w, h)
        }
        (None, Some(h), None) => {
            let (cx, cy) = match (cur_cx, cur_cy) {
                (Some(cx), Some(cy)) if cx > 0 && cy > 0 => (cx, cy),
                _ => {
                    return Err(ReviewError::Edit(
                        "cannot compute aspect-preserving width without existing positive figure dimensions"
                            .into(),
                    ));
                }
            };
            let aspect = cx as f64 / cy as f64;
            let w = ((h as f64) * aspect).round().max(1.0) as u64;
            (w, h)
        }
        (None, None, Some(s)) => {
            let scale = validate_positive_finite("scale", s)?;
            let (cx, cy) = match (cur_cx, cur_cy) {
                (Some(cx), Some(cy)) if cx > 0 && cy > 0 => (cx, cy),
                _ => {
                    return Err(ReviewError::Edit(
                        "cannot apply scale without existing positive figure dimensions".into(),
                    ));
                }
            };
            let w = ((cx as f64) * scale).round().max(1.0) as u64;
            let h = ((cy as f64) * scale).round().max(1.0) as u64;
            (w, h)
        }
        _ => unreachable!(),
    };

    let mut clamped = false;
    if !spec.allow_overflow && target.0 > max_width_emu {
        let ratio = max_width_emu as f64 / target.0 as f64;
        target.0 = max_width_emu.max(1);
        target.1 = ((target.1 as f64) * ratio).round().max(1.0) as u64;
        clamped = true;
    }

    Ok((Some(target), clamped))
}

fn queue_doc_pr_attr_patches(
    patches: &mut PatchSet,
    base_offset: usize,
    xml_buf: &str,
    doc_pr_open: ByteSpan,
    updates: &[(&str, &str)],
) -> Result<(), ReviewError> {
    let tag_slice = doc_pr_open.slice(xml_buf);
    let mut inserts = String::new();
    for &(attr_name, val) in updates {
        let escaped = escape_xml_attr(val);
        if let Some((a_start, a_end)) = find_xml_attr_span(tag_slice, attr_name) {
            patches.replace(
                ByteSpan {
                    start: base_offset + doc_pr_open.start + a_start,
                    end: base_offset + doc_pr_open.start + a_end,
                },
                format!(r#"{attr_name}="{escaped}""#),
            );
        } else {
            inserts.push_str(&format!(r#" {attr_name}="{escaped}""#));
        }
    }
    if !inserts.is_empty() {
        let trimmed = tag_slice.trim_end();
        let rel_insert = if trimmed.ends_with("/>") {
            trimmed.len() - 2
        } else if trimmed.ends_with('>') {
            trimmed.len() - 1
        } else {
            return Err(ReviewError::Xml("malformed <wp:docPr> open tag".into()));
        };
        patches.insert_at(base_offset + doc_pr_open.start + rel_insert, inserts);
    }
    Ok(())
}

/// Surgically edits post-insert DrawingML figure properties (`descr` alt-text, `title`,
/// aspect-preserving resize with section margin clamping, and `<wp:inline>` <-> `<wp:anchor>`
/// wrap/align conversion) via `PatchSet`. Returns `(doc_xml, report)` with `modified == false`
/// and untouched XML when requested properties already match current state.
pub fn patch_figure_properties(
    doc_xml: &str,
    rels_xml: Option<&str>,
    selector: &FigureSelector,
    spec: &FigurePropsUpdate,
) -> Result<(String, FigurePropsReport), ReviewError> {
    let figures = list_figures(doc_xml, rels_xml)?;
    let fig = resolve_figure(doc_xml, &figures, selector)?;
    let drawing_xml = fig.drawing_span.slice(doc_xml);
    let layout = inspect_drawing_layout(drawing_xml)?;

    let max_w_emu = section_textwidth_emu(doc_xml, Some(fig.para_index));
    let (target_dims, clamped_to_margin) =
        compute_resized_emu(fig.cx_emu, fig.cy_emu, spec, max_w_emu)?;

    let descr_needed = spec
        .descr
        .as_deref()
        .filter(|want| layout.doc_pr_descr.as_deref() != Some(*want));
    let title_needed = spec
        .title
        .as_deref()
        .filter(|want| layout.doc_pr_title.as_deref() != Some(*want));

    let resized = match target_dims {
        Some((new_cx, new_cy)) => {
            !layout.extent_spans.is_empty()
                && layout
                    .extent_spans
                    .iter()
                    .any(|ext| ext.cx != new_cx || ext.cy != new_cy)
        }
        None => false,
    };

    let target_wrap = spec
        .wrap
        .or(layout.current_wrap)
        .unwrap_or(FigureWrapMode::Inline);
    if target_wrap == FigureWrapMode::Inline && spec.h_align.is_some() {
        return Err(ReviewError::Edit(
            "horizontal alignment (h_align) requires a floating wrap mode (top-bottom|square|tight|through|behind|in-front), not inline".into(),
        ));
    }

    let wrap_updated = match spec.wrap {
        Some(want) => {
            if want == FigureWrapMode::Inline {
                layout.is_anchor
            } else {
                !layout.is_anchor || layout.current_wrap != Some(want)
            }
        }
        None => false,
    };

    let align_updated = if target_wrap == FigureWrapMode::Inline {
        false
    } else if let Some(want_align) = spec.h_align {
        layout.current_h_align != Some(want_align) || !layout.is_anchor
    } else {
        false
    };

    let final_cx = target_dims.map(|(w, _)| w).or(fig.cx_emu);
    let final_cy = target_dims.map(|(_, h)| h).or(fig.cy_emu);
    let final_descr = spec
        .descr
        .as_deref()
        .map(str::to_string)
        .or_else(|| layout.doc_pr_descr.clone());
    let final_title = spec
        .title
        .as_deref()
        .map(str::to_string)
        .or_else(|| layout.doc_pr_title.clone());
    let final_h_align = if target_wrap == FigureWrapMode::Inline {
        None
    } else {
        spec.h_align
            .or(layout.current_h_align)
            .or(Some(FigureHAlign::Center))
    };

    let descr_updated = descr_needed.is_some();
    let title_updated = title_needed.is_some();
    let modified = descr_updated || title_updated || resized || wrap_updated || align_updated;

    let report = FigurePropsReport {
        figure_index: fig.index,
        para_index: fig.para_index,
        blip_rid: fig.blip_rid.clone(),
        modified,
        descr_updated,
        title_updated,
        resized,
        clamped_to_margin,
        wrap_updated,
        align_updated,
        cx_emu: final_cx,
        cy_emu: final_cy,
        wrap_mode: Some(target_wrap.as_str().to_string()),
        h_align: final_h_align.map(|a| a.as_wp_align().to_string()),
        descr: final_descr,
        title: final_title,
    };

    if !modified {
        return Ok((doc_xml.to_string(), report));
    }

    let mut doc_pr_updates: Vec<(&str, &str)> = Vec::new();
    if let Some(d) = descr_needed {
        doc_pr_updates.push(("descr", d));
    }
    if let Some(t) = title_needed {
        doc_pr_updates.push(("title", t));
    }

    if !wrap_updated {
        let mut patches = PatchSet::new();
        let base = fig.drawing_span.start;

        if !doc_pr_updates.is_empty() {
            let doc_pr_open = layout
                .doc_pr_open
                .ok_or_else(|| ReviewError::Xml("missing <wp:docPr> inside <w:drawing>".into()))?;
            queue_doc_pr_attr_patches(
                &mut patches,
                base,
                drawing_xml,
                doc_pr_open,
                &doc_pr_updates,
            )?;
        }

        if resized && let Some((new_cx, new_cy)) = target_dims {
            for ext in &layout.extent_spans {
                let orig = ext.span.slice(drawing_xml);
                let close = if orig.trim_end().ends_with("/>") {
                    "/>"
                } else {
                    ">"
                };
                patches.replace(
                    ByteSpan {
                        start: base + ext.span.start,
                        end: base + ext.span.end,
                    },
                    format!(r#"<{} cx="{new_cx}" cy="{new_cy}"{close}"#, ext.tag_name),
                );
            }
        }

        if align_updated && let Some(want_align) = spec.h_align {
            let pos_h = layout.position_h.ok_or_else(|| {
                ReviewError::Xml("missing <wp:positionH> inside <wp:anchor>".into())
            })?;
            patches.replace(
                ByteSpan {
                    start: base + pos_h.start,
                    end: base + pos_h.end,
                },
                format!(
                    r#"<wp:positionH relativeFrom="column"><wp:align>{}</wp:align></wp:positionH>"#,
                    want_align.as_wp_align()
                ),
            );
        }

        let updated = patches.apply(doc_xml)?;
        return Ok((updated, report));
    }

    // Wrap conversion path: apply inner edits (docPr/extents) inside `drawing_xml` first,
    // then rebuild the <wp:inline> / <wp:anchor> container in strict ECMA-376 child order.
    let mut inner_patches = PatchSet::new();
    if !doc_pr_updates.is_empty() {
        let doc_pr_open = layout
            .doc_pr_open
            .ok_or_else(|| ReviewError::Xml("missing <wp:docPr> inside <w:drawing>".into()))?;
        queue_doc_pr_attr_patches(
            &mut inner_patches,
            0,
            drawing_xml,
            doc_pr_open,
            &doc_pr_updates,
        )?;
    }
    if resized && let Some((new_cx, new_cy)) = target_dims {
        for ext in &layout.extent_spans {
            let orig = ext.span.slice(drawing_xml);
            let close = if orig.trim_end().ends_with("/>") {
                "/>"
            } else {
                ">"
            };
            inner_patches.replace(
                ext.span,
                format!(r#"<{} cx="{new_cx}" cy="{new_cy}"{close}"#, ext.tag_name),
            );
        }
    }

    let inner_updated_drawing = if inner_patches.is_empty() {
        drawing_xml.to_string()
    } else {
        inner_patches.apply(drawing_xml)?
    };
    let refreshed = inspect_drawing_layout(&inner_updated_drawing)?;

    let extent_xml = refreshed
        .extent
        .map(|sp| sp.slice(&inner_updated_drawing))
        .ok_or_else(|| ReviewError::Xml("missing <wp:extent> inside drawing".into()))?;
    let effect_extent_xml = refreshed
        .effect_extent
        .map(|sp| sp.slice(&inner_updated_drawing))
        .unwrap_or(r#"<wp:effectExtent l="0" t="0" r="0" b="0"/>"#);
    let doc_pr_xml = refreshed
        .doc_pr
        .map(|sp| sp.slice(&inner_updated_drawing))
        .ok_or_else(|| ReviewError::Xml("missing <wp:docPr> inside drawing".into()))?;
    let cnv_xml = refreshed
        .cnv_graphic_frame_pr
        .map(|sp| sp.slice(&inner_updated_drawing))
        .unwrap_or(r#"<wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr>"#);
    let graphic_xml = refreshed
        .graphic
        .map(|sp| sp.slice(&inner_updated_drawing))
        .ok_or_else(|| ReviewError::Xml("missing <a:graphic> inside drawing".into()))?;

    let new_container_xml = if target_wrap == FigureWrapMode::Inline {
        format!(
            r#"<wp:inline distT="{}" distB="{}" distL="{}" distR="{}">{extent_xml}{effect_extent_xml}{doc_pr_xml}{cnv_xml}{graphic_xml}</wp:inline>"#,
            escape_xml_attr(&refreshed.dist_t),
            escape_xml_attr(&refreshed.dist_b),
            escape_xml_attr(&refreshed.dist_l),
            escape_xml_attr(&refreshed.dist_r),
        )
    } else {
        let behind_doc = if matches!(target_wrap, FigureWrapMode::Behind) {
            "1"
        } else {
            "0"
        };
        let simple_pos_xml = refreshed
            .simple_pos
            .map(|sp| sp.slice(&inner_updated_drawing))
            .unwrap_or(r#"<wp:simplePos x="0" y="0"/>"#);
        let align_val = final_h_align.unwrap_or(FigureHAlign::Center).as_wp_align();
        let position_h_xml = if spec.h_align.is_none() {
            refreshed
                .position_h
                .map(|sp| sp.slice(&inner_updated_drawing).to_string())
                .unwrap_or_else(|| {
                    format!(
                        r#"<wp:positionH relativeFrom="column"><wp:align>{align_val}</wp:align></wp:positionH>"#
                    )
                })
        } else {
            format!(
                r#"<wp:positionH relativeFrom="column"><wp:align>{align_val}</wp:align></wp:positionH>"#
            )
        };
        let position_v_xml = refreshed
            .position_v
            .map(|sp| sp.slice(&inner_updated_drawing))
            .unwrap_or(
                r#"<wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>"#,
            );
        let wrap_xml = anchor_wrap_xml(target_wrap);
        let mut trailing_xml = String::new();
        for sp in &refreshed.trailing_children {
            trailing_xml.push_str(sp.slice(&inner_updated_drawing));
        }

        // ECMA-376 CT_Anchor strict child order:
        // simplePos -> positionH -> positionV -> extent -> effectExtent -> wrap* -> docPr -> cNvGraphicFramePr -> graphic
        format!(
            r#"<wp:anchor distT="{}" distB="{}" distL="{}" distR="{}" simplePos="0" relativeHeight="{}" behindDoc="{behind_doc}" locked="{}" layoutInCell="{}" allowOverlap="{}">{simple_pos_xml}{position_h_xml}{position_v_xml}{extent_xml}{effect_extent_xml}{wrap_xml}{doc_pr_xml}{cnv_xml}{graphic_xml}{trailing_xml}</wp:anchor>"#,
            escape_xml_attr(&refreshed.dist_t),
            escape_xml_attr(&refreshed.dist_b),
            escape_xml_attr(&refreshed.dist_l),
            escape_xml_attr(&refreshed.dist_r),
            escape_xml_attr(&refreshed.relative_height),
            escape_xml_attr(&refreshed.locked),
            escape_xml_attr(&refreshed.layout_in_cell),
            escape_xml_attr(&refreshed.allow_overlap),
        )
    };

    let mut drawing_patches = PatchSet::new();
    drawing_patches.replace(refreshed.container_span, new_container_xml);
    let final_drawing = drawing_patches.apply(&inner_updated_drawing)?;

    let mut doc_patches = PatchSet::new();
    doc_patches.replace(fig.drawing_span, final_drawing);
    let updated_doc = doc_patches.apply(doc_xml)?;
    Ok((updated_doc, report))
}

/// Auto-fix helper that clamps any DrawingML figures wider than `section_textwidth_emu`
/// down to the printable column width while preserving aspect ratio (zero-touch no-op when
/// all figures already fit within margins).
pub fn fix_figure_margin_overflows(
    doc_xml: &str,
) -> Result<(String, FigureOverflowFixReport), ReviewError> {
    let figures = list_figures(doc_xml, None)?;
    let mut patches = PatchSet::new();
    let mut items = Vec::new();

    for fig in figures {
        let (Some(cx), Some(cy)) = (fig.cx_emu, fig.cy_emu) else {
            continue;
        };
        if cx == 0 || cy == 0 || fig.extent_spans.is_empty() {
            continue;
        }
        let max_w = section_textwidth_emu(doc_xml, Some(fig.para_index));
        if cx <= max_w {
            continue;
        }
        let ratio = max_w as f64 / cx as f64;
        let new_cx = max_w.max(1);
        let new_cy = ((cy as f64) * ratio).round().max(1.0) as u64;

        for ext in &fig.extent_spans {
            let orig = ext.span.slice(doc_xml);
            let close = if orig.trim_end().ends_with("/>") {
                "/>"
            } else {
                ">"
            };
            patches.replace(
                ext.span,
                format!(r#"<{} cx="{new_cx}" cy="{new_cy}"{close}"#, ext.tag_name),
            );
        }

        items.push(FigureOverflowFixItem {
            figure_index: fig.index,
            para_index: fig.para_index,
            old_cx_emu: cx,
            old_cy_emu: cy,
            new_cx_emu: new_cx,
            new_cy_emu: new_cy,
            printable_width_emu: max_w,
        });
    }

    if items.is_empty() {
        return Ok((
            doc_xml.to_string(),
            FigureOverflowFixReport {
                modified: false,
                fixed_count: 0,
                items,
            },
        ));
    }

    let updated = patches.apply(doc_xml)?;
    let fixed_count = items.len();
    Ok((
        updated,
        FigureOverflowFixReport {
            modified: true,
            fixed_count,
            items,
        },
    ))
}

/// Typography and alignment options for an inserted figure's caption paragraph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureCaptionOptions {
    pub align: AlignKind,
    pub style_id: Option<String>,
    pub font: Option<String>,
    pub east_asia: Option<String>,
    pub size_half_pt: Option<u16>,
}

impl Default for FigureCaptionOptions {
    fn default() -> Self {
        Self {
            align: AlignKind::Left,
            style_id: None,
            font: None,
            east_asia: None,
            size_half_pt: None,
        }
    }
}

/// Layout and caption options for [`insert_figure_paragraph_with_opts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureInsertOptions {
    pub wrap: FigureWrapMode,
    pub h_align: FigureHAlign,
    pub keep_with_caption: bool,
    pub caption: FigureCaptionOptions,
}

impl Default for FigureInsertOptions {
    fn default() -> Self {
        Self {
            wrap: FigureWrapMode::Inline,
            h_align: FigureHAlign::Center,
            keep_with_caption: true,
            caption: FigureCaptionOptions::default(),
        }
    }
}

#[derive(Default)]
struct StyleRunOverrides {
    based_on: Option<String>,
    font: Option<String>,
    east_asia_font: Option<String>,
    size_half_pt: Option<u16>,
    color: Option<String>,
}

fn parse_all_style_run_overrides(styles_xml: &str) -> HashMap<String, StyleRunOverrides> {
    let mut map = HashMap::new();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut in_style = false;
    let mut depth = 0usize;
    let mut in_rpr = false;
    let mut cur_id = String::new();
    let mut cur = StyleRunOverrides::default();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if !in_style && qn.as_ref() == "w:style" {
                    in_style = true;
                    depth = 1;
                    in_rpr = false;
                    cur_id.clear();
                    cur = StyleRunOverrides::default();
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:styleId" {
                            cur_id = a.value.to_string();
                        }
                    }
                } else if in_style {
                    depth += 1;
                    if depth == 2 && qn.as_ref() == "w:rPr" {
                        in_rpr = true;
                    }
                }
            }
            Ok(Event::Empty(ref e)) if in_style => {
                let qn = e.name();
                if depth == 1 && qn.as_ref() == "w:basedOn" {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" && !a.value.is_empty() {
                            cur.based_on = Some(a.value.to_string());
                        }
                    }
                } else if in_rpr {
                    match qn.as_ref() {
                        "w:rFonts" => {
                            for a in e.attributes().flatten() {
                                match a.key.as_ref() {
                                    "w:ascii" | "w:hAnsi" if !a.value.is_empty() => {
                                        cur.font = Some(a.value.to_string());
                                    }
                                    "w:eastAsia" if !a.value.is_empty() => {
                                        cur.east_asia_font = Some(a.value.to_string());
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "w:sz" => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:val"
                                    && let Ok(sz) = a.value.trim().parse::<u16>()
                                    && sz > 0
                                {
                                    cur.size_half_pt = Some(sz);
                                }
                            }
                        }
                        "w:color" => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:val"
                                    && !a.value.is_empty()
                                    && !a.value.eq_ignore_ascii_case("auto")
                                {
                                    cur.color = Some(a.value.to_string());
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(ref e)) if in_style => {
                if depth == 2 && e.name().as_ref() == "w:rPr" {
                    in_rpr = false;
                }
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    in_style = false;
                    if !cur_id.is_empty() {
                        map.insert(std::mem::take(&mut cur_id), std::mem::take(&mut cur));
                    }
                }
            }
            _ => {}
        }
    }
    map
}

fn apply_style_run_overrides(styles_xml: &str, style_id: &str, target: &mut RunStyle) {
    let map = parse_all_style_run_overrides(styles_xml);
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur_id = Some(style_id.to_string());
    for _ in 0..10 {
        let Some(sid) = cur_id.take() else {
            break;
        };
        if !seen.insert(sid.clone()) {
            break;
        }
        if let Some(node) = map.get(&sid) {
            cur_id = node.based_on.clone();
            chain.push(node);
        } else {
            break;
        }
    }
    for node in chain.into_iter().rev() {
        if let Some(ref f) = node.font {
            target.font = f.clone();
        }
        if let Some(ref ea) = node.east_asia_font {
            target.east_asia_font = Some(ea.clone());
        }
        if let Some(sz) = node.size_half_pt {
            target.size_half_pt = sz;
        }
        if let Some(ref c) = node.color {
            target.color = Some(c.clone());
        }
    }
}

/// Inserts a new paragraph containing `<w:drawing>` (plus optional styled caption paragraph)
/// after `after_para_idx` (or appends at the end of `w:body` if `after_para_idx` is `None`),
/// honoring inline alignment, `<w:keepNext/>` binding with caption, and caption typography.
pub fn insert_figure_paragraph_with_opts(
    doc_xml: &str,
    drawing_xml: &str,
    caption: Option<&str>,
    after_para_idx: Option<usize>,
    styles_xml: Option<&str>,
    opts: &FigureInsertOptions,
) -> Result<(String, usize), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let insert_offset = if let Some(idx) = after_para_idx {
        let para = index
            .paragraphs
            .get(idx)
            .ok_or_else(|| ReviewError::Edit(format!("paragraph index {idx} out of range")))?;
        para.span.end
    } else {
        find_body_end_insert_offset(doc_xml)?
            .ok_or_else(|| ReviewError::Xml("missing <w:sectPr>/<w:body>".into()))?
    };

    let clean_cap = caption.filter(|c| !c.trim().is_empty());
    let keep_next_xml = if clean_cap.is_some() && opts.keep_with_caption {
        "<w:keepNext/>"
    } else {
        ""
    };
    let fig_jc = if opts.wrap == FigureWrapMode::Inline {
        opts.h_align.as_wp_align()
    } else {
        "center"
    };
    let fig_para_xml = format!(
        r#"<w:p><w:pPr>{keep_next_xml}<w:jc w:val="{fig_jc}"/></w:pPr><w:r>{drawing_xml}</w:r></w:p>"#
    );

    let cap_para_xml = if let Some(cap) = clean_cap {
        let resolved_style_id = match (&opts.caption.style_id, styles_xml) {
            (Some(req), Some(sx)) => {
                Some(crate::styles::resolve_style_id(sx, req).unwrap_or_else(|| req.clone()))
            }
            (Some(req), None) => Some(req.clone()),
            (None, Some(sx)) => crate::styles::resolve_style_id(sx, "Caption"),
            (None, None) => None,
        };

        // Fallback order: explicit flags -> Caption style in styles.xml -> anchor paragraph -> RunStyle::default()
        let mut cap_style = if let Some(anchor_idx) = after_para_idx
            && let Some(anchor_para) = index.paragraphs.get(anchor_idx)
        {
            extract_para_style_template(anchor_para.span.slice(doc_xml)).run_style
        } else {
            RunStyle::default()
        };
        if let (Some(sid), Some(sx)) = (resolved_style_id.as_deref(), styles_xml) {
            apply_style_run_overrides(sx, sid, &mut cap_style);
        }
        if let Some(ref font) = opts.caption.font {
            cap_style.font = font.clone();
        }
        if let Some(ref ea) = opts.caption.east_asia {
            cap_style.east_asia_font = Some(ea.clone());
        }
        if let Some(sz) = opts.caption.size_half_pt {
            cap_style.size_half_pt = sz;
        }

        let pstyle_xml = resolved_style_id
            .as_deref()
            .map(|sid| format!(r#"<w:pStyle w:val="{}"/>"#, escape_xml_attr(sid)))
            .unwrap_or_default();
        let cap_jc = opts.caption.align.as_w_val();
        let run = RunBuilder::from_style(cap, &cap_style).build_xml();
        format!(r#"<w:p><w:pPr>{pstyle_xml}<w:jc w:val="{cap_jc}"/></w:pPr>{run}</w:p>"#)
    } else {
        String::new()
    };

    let mut patches = PatchSet::new();
    patches.insert_at(insert_offset, format!("{fig_para_xml}{cap_para_xml}"));
    let updated = patches.apply(doc_xml)?;

    let new_para_idx = match after_para_idx {
        Some(idx) => idx + 1,
        None => index.paragraphs.len(),
    };
    Ok((updated, new_para_idx))
}

/// Simultaneous, collision-free renumbering rule for `Figure N` / `Fig. N` references.
#[derive(Debug, Clone)]
pub enum RenumberRule {
    Shift { from: usize, delta: isize },
    Map(HashMap<usize, usize>),
}

impl RenumberRule {
    pub fn apply_num(&self, n: usize) -> Option<usize> {
        match self {
            RenumberRule::Shift { from, delta } => {
                if n < *from {
                    return None;
                }
                let shifted = n as isize + *delta;
                if shifted <= 0 || shifted as usize == n {
                    None
                } else {
                    Some(shifted as usize)
                }
            }
            RenumberRule::Map(m) => m.get(&n).copied().filter(|&new_n| new_n != n),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenumberChange {
    pub para_index: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenumberReport {
    pub replacements: usize,
    pub paragraphs_modified: usize,
    pub changes: Vec<RenumberChange>,
}

fn figure_renumber_regex() -> Option<&'static Regex> {
    static RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?((?i:Figures?|Figs?\.?)|图)(\s*)([Ss]?)(\d+)([a-zA-Z]?)",
        )
        .ok()
    });
    RE.as_ref()
}

/// Safely renumbers `Figure N` / `Fig. N` citations across editable prose & captions
/// in a single simultaneous pass (preventing `3->4` colliding into `4->5`), skipping
/// `Extended Data Fig.` and `Supplementary Fig.` unless specifically targeted, and
/// supporting Track Changes (`--track`).
pub fn renumber_figures(
    doc_xml: &str,
    rule: &RenumberRule,
    opts: &EditOptions,
) -> Result<(String, RenumberReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let mut tb = TrackChangeBuilder::new(
        &opts.author,
        opts.resolved_date(),
        index.revision_stats.max_id,
    );
    let fig_re = figure_renumber_regex()
        .ok_or_else(|| ReviewError::Edit("failed to compile figure renumber regex".into()))?;

    let mut patches = PatchSet::new();
    let mut changes = Vec::new();
    let mut modified_paras = std::collections::BTreeSet::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let final_text = para.final_text.trim();
        if final_text.is_empty()
            || !final_text.as_bytes().iter().any(|b| b.is_ascii_digit())
            || !fig_re.is_match(final_text)
        {
            continue;
        }
        let style = extract_para_style_template(para.span.slice(doc_xml));
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in fig_re.captures_iter(hay) {
                let (Some(full), Some(prefix_m), Some(num_match)) =
                    (caps.get(0), caps.get(2), caps.get(5))
                else {
                    continue;
                };
                let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let prefix = prefix_m.as_str();
                let space = caps.get(3).map(|m| m.as_str()).unwrap_or("");
                let s_marker = caps.get(4).map(|m| m.as_str()).unwrap_or("");
                let panel = caps.get(6).map(|m| m.as_str()).unwrap_or("");

                if !extra_prefix.is_empty() || !s_marker.is_empty() {
                    continue;
                }
                if !prefix.is_ascii() {
                    if let Some(prev) = hay[..full.start()].chars().next_back()
                        && matches!(
                            prev,
                            '试' | '企'
                                | '意'
                                | '妄'
                                | '贪'
                                | '力'
                                | '宏'
                                | '蓝'
                                | '地'
                                | '拼'
                                | '构'
                                | '抠'
                                | '截'
                                | '草'
                                | '版'
                        )
                    {
                        continue;
                    }
                } else if let Some(prev) = hay[..full.start()].chars().next_back()
                    && (prev.is_ascii_alphanumeric() || prev == '_')
                {
                    continue;
                }
                let after = &hay[full.end()..];
                if let Some(rest) = after.strip_prefix('.') {
                    let ext_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
                    if (2..=5).contains(&ext_len)
                        && !matches!(
                            rest.as_bytes().get(ext_len).copied(),
                            Some(b'0'..=b'9') | Some(b'A'..=b'Z') | Some(b'a'..=b'z')
                        )
                    {
                        continue;
                    }
                }

                let Ok(old_num) = num_match.as_str().parse::<usize>() else {
                    continue;
                };
                let Some(new_num) = rule.apply_num(old_num) else {
                    continue;
                };

                let replacement = format!("{prefix}{space}{new_num}{panel}");

                local_edits.push((
                    full.start(),
                    full.end(),
                    full.as_str().to_string(),
                    replacement,
                ));
            }

            if local_edits.is_empty() {
                continue;
            }

            for (_, _, before, after) in &local_edits {
                changes.push(RenumberChange {
                    para_index: p_idx,
                    before: before.clone(),
                    after: after.clone(),
                });
                modified_paras.insert(p_idx);
            }

            let base_rpr = crate::track::cluster_base_rpr(&cluster, &style.run_style);
            let (patch_span, replacement_xml) = crate::track::build_cluster_edit_replacement(
                &cluster,
                &base_rpr,
                &local_edits,
                opts.track_changes,
                &mut tb,
            )?;

            patches.replace(patch_span, replacement_xml);
        }
    }

    let report = RenumberReport {
        replacements: changes.len(),
        paragraphs_modified: modified_paras.len(),
        changes,
    };

    if report.replacements == 0 {
        return Ok((doc_xml.to_string(), report));
    }
    Ok((patches.apply(doc_xml)?, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_png_and_jpeg_headers_and_aspect_ratio() {
        // Minimal 1200x600 PNG header bytes
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1200u32.to_be_bytes());
        png.extend_from_slice(&600u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        let info = read_image_info(&png).unwrap();
        assert_eq!(info.format, ImageFormat::Png);
        assert_eq!(info.width_px, 1200);
        assert_eq!(info.height_px, 600);

        let (cx, cy) =
            compute_target_emu_with_max_width(&info, Some(10.0), None, MAX_TEXTWIDTH_EMU);
        assert_eq!(cx, 3_600_000);
        assert_eq!(cy, 1_800_000);

        // Minimal JPEG SOI + SOF0 640x480
        let jpg = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x03, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        let jinfo = read_image_info(&jpg).unwrap();
        assert_eq!(jinfo.format, ImageFormat::Jpeg);
        assert_eq!(jinfo.width_px, 640);
        assert_eq!(jinfo.height_px, 480);
    }

    #[test]
    fn builds_four_piece_drawingml_preserving_root() {
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let (ct2, added) = ensure_image_content_type(ct, "png", "image/png").unwrap();
        assert!(added);
        assert!(ct2.contains(r#"Extension="png""#));
        assert!(ct2.find(r#"Extension="png""#).unwrap() < ct2.find("<Override").unwrap());

        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId3" Type="t" Target="styles.xml"/></Relationships>"#;
        let (rels2, rid) = append_image_relationship(rels, "media/image1.png").unwrap();
        assert_eq!(rid, "rId4");
        assert!(rels2.contains(r#"Target="media/image1.png""#));

        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Intro.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let drawing = build_drawing_xml(
            &rid,
            3_600_000,
            1_800_000,
            1,
            "Fig1",
            Some("desc"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        let (doc2, p_idx) = insert_figure_paragraph_with_opts(
            doc,
            &drawing,
            Some("Figure 1 | Test."),
            Some(0),
            None,
            &FigureInsertOptions::default(),
        )
        .unwrap();
        assert_eq!(p_idx, 1);
        verify_well_formed_xml(&doc2).unwrap();

        let figs = list_figures(&doc2, Some(&rels2)).unwrap();
        assert_eq!(figs.len(), 1);
        assert_eq!(figs[0].blip_rid.as_deref(), Some("rId4"));
        assert_eq!(
            figs[0].media_target.as_deref(),
            Some("word/media/image1.png")
        );
        assert_eq!(figs[0].cx_emu, Some(3_600_000));

        let doc3 = patch_drawing_dimensions(&doc2, &figs[0], 5_000_000, 2_500_000).unwrap();
        let figs2 = list_figures(&doc3, Some(&rels2)).unwrap();
        assert_eq!(figs2[0].cx_emu, Some(5_000_000));
        assert_eq!(figs2[0].cy_emu, Some(2_500_000));
    }

    #[test]
    fn renumbers_figures_without_collision_and_skips_extended_data() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>As shown in Fig. 3 and Figure 4a, plus Extended Data Fig. 3.</w:t></w:r></w:p></w:body></w:document>"#;
        let opts = EditOptions {
            track_changes: false,
            author: "Tester".into(),
            date_iso: None,
            mode: crate::RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let rule = RenumberRule::Shift { from: 3, delta: 1 };
        let (out, rep) = renumber_figures(doc, &rule, &opts).unwrap();
        assert_eq!(rep.replacements, 2);
        assert!(out.contains("Fig. 4 and Figure 5a, plus Extended Data Fig. 3."));

        let mut swap = HashMap::new();
        swap.insert(4, 5);
        swap.insert(5, 4);
        let (swapped, srep) = renumber_figures(&out, &RenumberRule::Map(swap), &opts).unwrap();
        assert_eq!(srep.replacements, 2);
        assert!(swapped.contains("Fig. 5 and Figure 4a"));
    }

    #[test]
    fn parses_svg_dimensions_rejects_heic_webp_tiff_and_builds_svg_blip_drawing() {
        let svg_vb = br#"<?xml version="1.0" encoding="UTF-8"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 400"><rect width="800" height="400"/></svg>"#;
        let info_vb = read_image_info(svg_vb).unwrap();
        assert_eq!(info_vb.format, ImageFormat::Svg);
        assert_eq!(info_vb.width_px, 800);
        assert_eq!(info_vb.height_px, 400);
        assert_eq!(info_vb.format.ext(), "svg");
        assert_eq!(info_vb.format.content_type(), "image/svg+xml");

        let svg_cm = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10cm" height="5cm" viewBox="0 0 100 50"/>"#;
        let info_cm = read_image_info(svg_cm).unwrap();
        assert_eq!(info_cm.format, ImageFormat::Svg);
        assert_eq!(info_cm.width_px, 378);
        assert_eq!(info_cm.height_px, 189);

        // Unsupported formats return clear actionable errors instructing PNG/JPEG/SVG conversion
        let tiff_err = read_image_info(b"II*\x00\x08\x00\x00\x00")
            .unwrap_err()
            .to_string();
        assert!(
            tiff_err.contains("TIFF") && tiff_err.contains("PNG, JPEG, or SVG"),
            "got: {tiff_err}"
        );
        let webp_err = read_image_info(b"RIFF\x24\x00\x00\x00WEBP")
            .unwrap_err()
            .to_string();
        assert!(
            webp_err.contains("WebP") && webp_err.contains("PNG, JPEG, or SVG"),
            "got: {webp_err}"
        );
        let heic_err = read_image_info(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00heicmif1")
            .unwrap_err()
            .to_string();
        assert!(
            heic_err.contains("HEIC") && heic_err.contains("PNG, JPEG, or SVG"),
            "got: {heic_err}"
        );

        // Content type + SVG+PNG fallback drawing + SVG-only drawing
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let (ct2, added) = ensure_svg_content_type(ct).unwrap();
        assert!(added);
        assert!(ct2.contains(r#"Extension="svg" ContentType="image/svg+xml""#));
        assert!(!ensure_svg_content_type(&ct2).unwrap().1);

        let drawing_fb = build_svg_drawing_xml_with_wrap(
            Some("rId4"),
            "rId5",
            3_600_000,
            1_800_000,
            1,
            "VectorFig1",
            Some("Vector chart"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        verify_well_formed_xml(&drawing_fb).unwrap();
        assert!(drawing_fb.contains(r#"<a:blip r:embed="rId4">"#));
        assert!(drawing_fb.contains(r#"uri="{96DAC541-7B7A-43D3-8B79-37D633B846F1}""#));
        assert!(drawing_fb.contains(
            r#"<asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="rId5"/>"#
        ));

        let drawing_only = build_svg_drawing_xml_with_wrap(
            None,
            "rId5",
            3_600_000,
            1_800_000,
            2,
            "SvgOnly",
            None,
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        verify_well_formed_xml(&drawing_only).unwrap();
        assert!(drawing_only.contains(r#"<a:blip r:embed="rId5">"#));
        assert!(drawing_only.contains(r#"<asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="rId5"/>"#));

        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Intro.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId4" Type="t" Target="media/image1.png"/><Relationship Id="rId5" Type="t" Target="media/image2.svg"/></Relationships>"#;
        let (doc2, _) = insert_figure_paragraph_with_opts(
            doc,
            &drawing_fb,
            Some("Fig. 1 | Vector."),
            Some(0),
            None,
            &FigureInsertOptions::default(),
        )
        .unwrap();
        verify_well_formed_xml(&doc2).unwrap();
        let figs = list_figures(&doc2, Some(rels)).unwrap();
        assert_eq!(figs.len(), 1);
        assert_eq!(figs[0].blip_rid.as_deref(), Some("rId4"));
    }

    #[test]
    fn renumber_figures_prefilter_skips_non_matching_and_matches_split_runs() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>No figure mentions here at all, 2024.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">See Fig. </w:t></w:r><w:r><w:t>2b</w:t></w:r><w:r><w:t> and Extended Data Fig. 2.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let opts = EditOptions {
            track_changes: false,
            author: "Tester".into(),
            date_iso: None,
            mode: crate::RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (out, rep) =
            renumber_figures(doc, &RenumberRule::Shift { from: 2, delta: 3 }, &opts).unwrap();
        assert_eq!(rep.replacements, 1);
        assert_eq!(rep.paragraphs_modified, 1);
        let idx = DocumentIndex::parse(&out).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            "No figure mentions here at all, 2024."
        );
        assert_eq!(
            idx.paragraphs[1].final_text,
            "See Fig. 5b and Extended Data Fig. 2."
        );
    }

    #[test]
    fn builds_floating_anchor_drawings_with_ecma376_order_and_wrap_modes() {
        let cases = [
            (
                FigureWrapMode::Inline,
                FigureHAlign::Center,
                false,
                "inline",
                "<wp:inline",
            ),
            (
                FigureWrapMode::TopBottom,
                FigureHAlign::Center,
                true,
                "top-bottom",
                "<wp:wrapTopAndBottom/>",
            ),
            (
                FigureWrapMode::Square,
                FigureHAlign::Left,
                true,
                "square",
                r#"<wp:wrapSquare wrapText="bothSides"/>"#,
            ),
            (
                FigureWrapMode::Tight,
                FigureHAlign::Right,
                true,
                "tight",
                r#"<wp:wrapTight wrapText="bothSides">"#,
            ),
            (
                FigureWrapMode::Behind,
                FigureHAlign::Left,
                true,
                "behind",
                r#"behindDoc="1""#,
            ),
            (
                FigureWrapMode::InFront,
                FigureHAlign::Right,
                true,
                "in-front",
                r#"behindDoc="0""#,
            ),
        ];

        for (wrap, align, expected_floating, expected_mode, expected_token) in cases {
            let drawing = build_drawing_xml(
                "rId5",
                3_600_000,
                1_800_000,
                42,
                "AnchorFig",
                Some("Floating test"),
                wrap,
                align,
            );
            verify_well_formed_xml(&drawing).unwrap();
            assert!(
                drawing.contains(expected_token),
                "mode={expected_mode}: {drawing}"
            );

            if expected_floating {
                assert!(drawing.contains("<wp:anchor "));
                assert!(!drawing.contains("<wp:inline"));
                assert!(drawing.contains(&format!(
                    r#"<wp:positionH relativeFrom="column"><wp:align>{}</wp:align></wp:positionH>"#,
                    align.as_wp_align()
                )));
                assert!(drawing.contains(r#"<wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>"#));

                // Strict ECMA-376 CT_Anchor child ordering
                let p_simple = drawing.find("<wp:simplePos").unwrap();
                let p_pos_h = drawing.find("<wp:positionH").unwrap();
                let p_pos_v = drawing.find("<wp:positionV").unwrap();
                let p_ext = drawing.find("<wp:extent").unwrap();
                let p_eff = drawing.find("<wp:effectExtent").unwrap();
                let p_wrap = drawing
                    .find("<wp:wrap")
                    .expect("expected wrap* element in wp:anchor");
                let p_docpr = drawing.find("<wp:docPr").unwrap();
                let p_cnv = drawing.find("<wp:cNvGraphicFramePr").unwrap();
                let p_graph = drawing.find("<a:graphic>").unwrap();
                assert!(p_simple < p_pos_h);
                assert!(p_pos_h < p_pos_v);
                assert!(p_pos_v < p_ext);
                assert!(p_ext < p_eff);
                assert!(p_eff < p_wrap);
                assert!(p_wrap < p_docpr);
                assert!(p_docpr < p_cnv);
                assert!(p_cnv < p_graph);
            }

            let doc = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r>{drawing}</w:r></w:p><w:sectPr/></w:body></w:document>"#
            );
            let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId5" Type="t" Target="media/image1.png"/></Relationships>"#;
            let figs = list_figures(&doc, Some(rels)).unwrap();
            assert_eq!(figs.len(), 1);
            assert_eq!(figs[0].is_floating, expected_floating);
            assert_eq!(figs[0].wrap_mode.as_deref(), Some(expected_mode));
        }
    }

    #[test]
    fn replace_figure_media_preserves_wp_anchor_and_positioning() {
        let mut drawing = build_drawing_xml(
            "rId4",
            3_600_000,
            1_800_000,
            9,
            "FloatFig",
            None,
            FigureWrapMode::Behind,
            FigureHAlign::Right,
        );
        drawing = drawing.replacen(
            "<wp:posOffset>0</wp:posOffset>",
            "<wp:posOffset>123456</wp:posOffset>",
            1,
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r>{drawing}</w:r></w:p><w:sectPr/></w:body></w:document>"#
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId4" Type="t" Target="media/image1.png"/><Relationship Id="rId9" Type="t" Target="media/image2.svg"/><Relationship Id="rId10" Type="t" Target="media/image3.jpg"/></Relationships>"#;

        let figs = list_figures(&doc, Some(rels)).unwrap();
        assert!(figs[0].is_floating);

        // Replace PNG anchor with SVG -> anchor + behindDoc + posOffset preserved!
        let doc_svg = replace_figure_media_in_drawing(&doc, &figs[0], "rId9", true).unwrap();
        let figs_svg = list_figures(&doc_svg, Some(rels)).unwrap();
        let doc_svg_resized =
            patch_drawing_dimensions(&doc_svg, &figs_svg[0], 4_000_000, 2_000_000).unwrap();
        verify_well_formed_xml(&doc_svg_resized).unwrap();
        assert!(doc_svg_resized.contains(r#"<wp:anchor "#));
        assert!(doc_svg_resized.contains(r#"behindDoc="1""#));
        assert!(doc_svg_resized.contains(r#"<wp:posOffset>123456</wp:posOffset>"#));
        assert!(doc_svg_resized.contains(r#"<asvg:svgBlip"#));
        assert!(doc_svg_resized.contains(r#"r:embed="rId9""#));

        // Replace SVG anchor back with raster JPEG -> asvg:svgBlip cleanly stripped, anchor preserved!
        let figs_before_jpg = list_figures(&doc_svg_resized, Some(rels)).unwrap();
        let doc_jpg =
            replace_figure_media_in_drawing(&doc_svg_resized, &figs_before_jpg[0], "rId10", false)
                .unwrap();
        verify_well_formed_xml(&doc_jpg).unwrap();
        assert!(doc_jpg.contains(r#"<wp:anchor "#));
        assert!(doc_jpg.contains(r#"<wp:posOffset>123456</wp:posOffset>"#));
        assert!(!doc_jpg.contains("asvg:svgBlip"));
        assert!(doc_jpg.contains(r#"<a:blip r:embed="rId10"/>"#));
    }

    #[test]
    fn section_textwidth_emu_clamps_wide_images_per_portrait_and_landscape_sections() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:pPr><w:r><w:t>Portrait sect</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Landscape body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );

        let portrait_cap = section_textwidth_emu(doc, Some(0));
        let landscape_cap = section_textwidth_emu(doc, Some(1));
        let trailing_cap = section_textwidth_emu(doc, None);
        assert_eq!(portrait_cap, (11906 - 2880) * 635); // 5_731_510
        assert_eq!(landscape_cap, (16838 - 2880) * 635); // 8_863_330
        assert_eq!(trailing_cap, landscape_cap);

        let wide_info = ImageInfo {
            format: ImageFormat::Png,
            width_px: 1000,
            height_px: 500,
        };
        let (p_cx, p_cy) = compute_target_emu_with_max_width(&wide_info, None, None, portrait_cap);
        assert_eq!(p_cx, 5_731_510);
        assert_eq!(p_cy, 2_865_755);

        let (l_cx, l_cy) = compute_target_emu_with_max_width(&wide_info, None, None, landscape_cap);
        assert_eq!(l_cx, 8_863_330);
        assert_eq!(l_cy, 4_431_665);

        // Missing pgSz/pgMar falls back cleanly to DEFAULT_USABLE_WIDTH_TWIPS * 635 (A4 default)
        let bare = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>X</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        assert_eq!(
            section_textwidth_emu(bare, Some(0)),
            u64::from(crate::layout::DEFAULT_USABLE_WIDTH_TWIPS) * 635
        );
    }

    #[test]
    fn section_textwidth_emu_subtracts_gutter_for_audit_insert_and_autofix() {
        let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_bytes.extend_from_slice(&2400u32.to_be_bytes());
        png_bytes.extend_from_slice(&1200u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);

        // 16.10 cm = 5_796_000 EMU (> A4 with L=1304, R=1304, gutter=284 -> 9014 twips = 5_723_890 EMU = 15.90 cm)
        let wide_drawing = build_drawing_xml(
            "rId1",
            5_796_000,
            2_898_000,
            1,
            "GutterOverflow",
            Some("Fig"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r>{wide}</w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
            wide = wide_drawing,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="t" Target="media/fig.png"/></Relationships>"#;

        let max_w = section_textwidth_emu(&doc, Some(0));
        assert_eq!(max_w, 9014 * 635); // 5_723_890 EMU = 15.90 cm

        let rep = audit_figures_with_opts(
            &doc,
            Some(rels),
            None,
            None,
            &FigureAuditExtendedOptions::default(),
            |_| Some(png_bytes.as_slice()),
            |b| format!("len:{}", b.len()),
        )
        .unwrap();
        assert_eq!(rep.margin_overflow_count, 1);
        assert!(rep.figures[0].margin_overflow);
        assert_eq!(rep.figures[0].printable_width_cm, Some(15.9));
        assert!(
            rep.figures[0]
                .issues
                .iter()
                .any(|i| i.code == "FIGURE_MARGIN_OVERFLOW"
                    && i.message.contains("16.10 cm")
                    && i.message.contains("15.90 cm")),
            "{:?}",
            rep.figures[0].issues
        );

        let wide_info = inspect_image_dimensions(&png_bytes, Some("png")).unwrap();
        let insert_info = ImageInfo {
            format: wide_info.format,
            width_px: wide_info.width_px,
            height_px: wide_info.height_px,
        };
        let (ins_cx, ins_cy) = compute_target_emu_with_max_width(&insert_info, None, None, max_w);
        assert_eq!(ins_cx, 5_723_890);
        assert_eq!(ins_cy, 2_861_945);

        let (fixed_doc, fix_rep) = fix_figure_margin_overflows(&doc).unwrap();
        verify_well_formed_xml(&fixed_doc).unwrap();
        assert!(fix_rep.modified);
        assert_eq!(fix_rep.fixed_count, 1);
        assert_eq!(fix_rep.items[0].new_cx_emu, 5_723_890);
        assert_eq!(fix_rep.items[0].new_cy_emu, 2_861_945);
    }

    #[test]
    fn figure_audit_detects_png_alpha_jpeg_sof0_low_dpi_distortion_and_stale_source() {
        // 1) PNG RGBA (color_type=6) 600x300 rendered at 3x1 inches -> 200x300 DPI (<300) + aspect 2.0 vs 3.0 (33% distortion) + alpha
        let mut png_rgba = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_rgba.extend_from_slice(&600u32.to_be_bytes());
        png_rgba.extend_from_slice(&300u32.to_be_bytes());
        png_rgba.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let png_meta = inspect_image_dimensions(&png_rgba, Some("png")).unwrap();
        assert_eq!(png_meta.format, ImageFormat::Png);
        assert!(png_meta.has_alpha);
        assert_eq!(png_meta.color_type, Some(6));

        // 2) PNG RGB + tRNS transparency chunk
        let mut png_trns = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_trns.extend_from_slice(&900u32.to_be_bytes());
        png_trns.extend_from_slice(&900u32.to_be_bytes());
        png_trns.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        png_trns.extend_from_slice(&3u32.to_be_bytes());
        png_trns.extend_from_slice(b"tRNS\x00\x00\x00\x00\x00\x00\x00");
        let trns_meta = inspect_image_dimensions(&png_trns, Some("png")).unwrap();
        assert!(trns_meta.has_alpha);

        // 3) JPEG SOF0 1200x600 rendered at 2x1 inches -> 600x600 DPI, 0% distortion, opaque
        let jpg_sof0: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x02, 0x58, // height = 600
            0x04, 0xB0, // width = 1200
            0x03, 0x01, 0x11, 0x00, 0xFF, 0xD9,
        ];
        let jpg_meta = inspect_image_dimensions(&jpg_sof0, Some("jpg")).unwrap();
        assert_eq!(jpg_meta.format, ImageFormat::Jpeg);
        assert_eq!((jpg_meta.width_px, jpg_meta.height_px), (1200, 600));
        assert!(!jpg_meta.has_alpha);

        let svg_bytes =
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"/>"#.to_vec();

        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="2743200" cy="914400"/><wp:docPr id="1" name="Figure 4"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="1828800" cy="914400"/><wp:docPr id="2" name="Figure 5"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="457200"/><wp:docPr id="3" name="Fig 6"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId3"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let rels = concat!(
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Target="media/fig4.png"/>"#,
            r#"<Relationship Id="rId2" Target="media/photo.jpg"/>"#,
            r#"<Relationship Id="rId3" Target="media/plot.svg"/>"#,
            r#"</Relationships>"#,
        );
        let cands = vec![
            SourceMediaCandidate {
                redacted_path: "~/figs/fig4.png".to_string(),
                file_name: "fig4.png".to_string(),
                stem: "fig4".to_string(),
                ext: "png".to_string(),
                sha256: "disk_new_sha".to_string(),
            },
            SourceMediaCandidate {
                redacted_path: "~/figs/photo.jpg".to_string(),
                file_name: "photo.jpg".to_string(),
                stem: "photo".to_string(),
                ext: "jpg".to_string(),
                sha256: "len:17".to_string(),
            },
        ];

        let rep = audit_figures_with_opts(
            doc,
            Some(rels),
            Some("~/figs".to_string()),
            Some(&cands),
            &FigureAuditExtendedOptions::from(&FigureAuditOptions {
                min_dpi: 300.0,
                require_opaque: true,
            }),
            |p| match p {
                "word/media/fig4.png" => Some(png_rgba.clone()),
                "word/media/photo.jpg" => Some(jpg_sof0.clone()),
                "word/media/plot.svg" => Some(svg_bytes.clone()),
                _ => None,
            },
            |b| format!("len:{}", b.len()),
        )
        .unwrap();

        assert_eq!(rep.total_figures, 3);
        assert_eq!(rep.stale_count, 1);
        assert_eq!(rep.low_dpi_count, 1);
        assert_eq!(rep.alpha_count, 1);
        assert_eq!(rep.distortion_count, 1);

        let f0 = &rep.figures[0];
        assert_eq!(f0.source_status, FigureSourceStatus::Stale);
        let codes0: Vec<&str> = f0.issues.iter().map(|i| i.code.as_str()).collect();
        assert!(codes0.contains(&"FIG_LOW_DPI"));
        assert!(codes0.contains(&"FIG_ASPECT_DISTORTION"));
        assert!(codes0.contains(&"FIG_PNG_ALPHA"));
        assert!(codes0.contains(&"FIG_STALE_SOURCE"));

        let f1 = &rep.figures[1];
        assert_eq!(f1.source_status, FigureSourceStatus::Fresh);
        assert!(f1.issues.is_empty());

        let f2 = &rep.figures[2];
        assert!(f2.is_vector);
        assert_eq!(f2.source_status, FigureSourceStatus::Unmatched);
        assert!(f2.issues.is_empty());

        // Borrowed &[u8] slices from a preloaded map must yield the exact same report without cloning.
        let mut preloaded = std::collections::BTreeMap::new();
        preloaded.insert("word/media/fig4.png".to_string(), png_rgba);
        preloaded.insert("word/media/photo.jpg".to_string(), jpg_sof0);
        preloaded.insert("word/media/plot.svg".to_string(), svg_bytes);

        let rep_borrowed = audit_figures_with_opts(
            doc,
            Some(rels),
            Some("~/figs".to_string()),
            Some(&cands),
            &FigureAuditExtendedOptions::from(&FigureAuditOptions {
                min_dpi: 300.0,
                require_opaque: true,
            }),
            |p| preloaded.get(p).map(Vec::as_slice),
            |b| format!("len:{}", b.len()),
        )
        .unwrap();
        assert_eq!(rep_borrowed, rep);
    }

    #[test]
    fn replace_figure_media_strips_stale_src_rect_inside_blip_fill() {
        let base_drawing = build_drawing_xml(
            "rId4",
            3_600_000,
            1_800_000,
            12,
            "CroppedFig",
            Some("Cropped figure"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        // Inject stale <a:srcRect .../> inside <pic:blipFill> before <a:stretch>
        let cropped_drawing = base_drawing.replacen(
            "<a:stretch>",
            r#"<a:srcRect l="15000" t="10000" r="15000" b="20000"/><a:stretch>"#,
            1,
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r>{cropped_drawing}</w:r></w:p><w:sectPr/></w:body></w:document>"#
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId4" Type="t" Target="media/image1.png"/><Relationship Id="rId8" Type="t" Target="media/image2.png"/></Relationships>"#;

        let figs = list_figures(&doc, Some(rels)).unwrap();
        assert_eq!(figs.len(), 1);
        assert!(doc.contains("a:srcRect"));

        let replaced = replace_figure_media_in_drawing(&doc, &figs[0], "rId8", false).unwrap();
        verify_well_formed_xml(&replaced).unwrap();
        assert!(!replaced.contains("srcRect"), "got: {replaced}");
        assert!(replaced.contains(r#"<a:blip r:embed="rId8"/>"#));
        assert!(replaced.contains("<a:stretch><a:fillRect/></a:stretch>"));

        // Also cover fallback path when blip_span is None and <a:srcRect> uses start/end tags
        let non_empty_crop = base_drawing.replacen(
            "<a:stretch>",
            r#"<a:srcRect l="5000" t="5000"></a:srcRect><a:stretch>"#,
            1,
        );
        let doc_fallback = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r>{non_empty_crop}</w:r></w:p><w:sectPr/></w:body></w:document>"#
        );
        let mut fig_manual = list_figures(&doc_fallback, Some(rels)).unwrap().remove(0);
        fig_manual.blip_span = None;
        let replaced_fb =
            replace_figure_media_in_drawing(&doc_fallback, &fig_manual, "rId8", false).unwrap();
        verify_well_formed_xml(&replaced_fb).unwrap();
        assert!(!replaced_fb.contains("srcRect"), "got: {replaced_fb}");
        assert!(replaced_fb.contains(r#"r:embed="rId8""#));
        assert!(replaced_fb.contains("<a:stretch><a:fillRect/></a:stretch>"));
    }

    #[test]
    fn list_figures_guards_mc_fallback_and_supports_multipart_headers_footers() {
        let choice_drawing = build_drawing_xml(
            "rId4",
            3_600_000,
            1_800_000,
            10,
            "ChoiceFigure",
            Some("Primary vector figure"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        let fallback_drawing = build_drawing_xml(
            "rId99",
            1_000_000,
            1_000_000,
            10,
            "FallbackFigure",
            Some("Duplicate fallback"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><mc:AlternateContent><mc:Choice Requires="w14">{choice}</mc:Choice><mc:Fallback>{fallback}</mc:Fallback></mc:AlternateContent></w:r></w:p>"#,
                r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:p><w:r><w:t>Choice para</w:t></w:r></w:p></mc:Choice><mc:Fallback><w:p><w:r>{fallback}</w:r></w:p></mc:Fallback></mc:AlternateContent>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
            choice = choice_drawing,
            fallback = fallback_drawing,
        );
        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId4" Type="t" Target="media/image1.png"/><Relationship Id="rId99" Type="t" Target="media/fallback.png"/></Relationships>"#;

        let figs = list_figures(&doc, Some(doc_rels)).unwrap();
        assert_eq!(figs.len(), 1, "mc:Fallback drawings must not double-count");
        assert_eq!(figs[0].blip_rid.as_deref(), Some("rId4"));
        assert_eq!(figs[0].name.as_deref(), Some("ChoiceFigure"));

        let hdr_drawing = build_drawing_xml(
            "rId1",
            1_800_000,
            900_000,
            11,
            "HeaderLogo",
            Some("Header logo"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        let hdr_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r>{hdr_drawing}</w:r></w:p></w:hdr>"#
        );
        let hdr_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="t" Target="media/logo.png"/></Relationships>"#;

        let ftr_drawing = build_drawing_xml(
            "rId2",
            900_000,
            450_000,
            12,
            "FooterSeal",
            None,
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        let ftr_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r>{ftr_drawing}</w:r></w:p></w:ftr>"#
        );
        let ftr_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="t" Target="../word/media/seal.png"/></Relationships>"#;

        let doc_figs = list_figures_for_part("word/document.xml", &doc, Some(doc_rels)).unwrap();
        let hdr_figs = list_figures_for_part("word/header1.xml", &hdr_xml, Some(hdr_rels)).unwrap();
        let ftr_figs = list_figures_for_part("word/footer1.xml", &ftr_xml, Some(ftr_rels)).unwrap();

        assert_eq!(doc_figs.len() + hdr_figs.len() + ftr_figs.len(), 3);
        assert_eq!(doc_figs.len(), 1);
        assert_eq!(
            doc_figs[0].media_target.as_deref(),
            Some("word/media/image1.png")
        );
        assert_eq!(hdr_figs.len(), 1);
        assert_eq!(
            hdr_figs[0].media_target.as_deref(),
            Some("word/media/logo.png")
        );
        assert_eq!(ftr_figs.len(), 1);
        assert_eq!(
            ftr_figs[0].media_target.as_deref(),
            Some("word/media/seal.png")
        );
    }

    #[test]
    fn patch_figure_properties_edits_descr_title_resize_and_inline_anchor_with_zero_touch_noop() {
        let svg_drawing = build_svg_drawing_xml_with_wrap(
            Some("rId4"),
            "rId5",
            3_600_000, // 10 cm
            1_800_000, // 5 cm (2:1 aspect)
            1,
            "Figure 1",
            None,
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        // Second figure with caption "Figure 10 | ..." to ensure prefix matching doesn't collide
        let png_drawing = build_drawing_xml(
            "rId6",
            1_800_000,
            1_800_000,
            2,
            "Figure 10",
            Some("Existing & kept"),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );

        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r>{svg}</w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Figure 1 | Primary circulation schematic.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r>{png}</w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Figure 10 | Appendix panel.</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
            svg = svg_drawing,
            png = png_drawing,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId4" Type="t" Target="media/fig1.png"/><Relationship Id="rId5" Type="t" Target="media/fig1.svg"/><Relationship Id="rId6" Type="t" Target="media/fig10.png"/></Relationships>"#;

        // 1) Target by caption "Figure 1" -> edit descr + title + aspect-preserving width_cm=8.0
        let (doc1, rep1) = patch_figure_properties(
            &doc,
            Some(rels),
            &FigureSelector::Caption("Figure 1".to_string()),
            &FigurePropsUpdate {
                descr: Some("A & B <test> \"alt\"".to_string()),
                title: Some("Main Schematic".to_string()),
                width_cm: Some(8.0),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc1).unwrap();
        assert!(rep1.modified);
        assert!(rep1.descr_updated);
        assert!(rep1.title_updated);
        assert!(rep1.resized);
        assert!(!rep1.clamped_to_margin);
        assert_eq!(rep1.cx_emu, Some(2_880_000)); // 8 cm
        assert_eq!(rep1.cy_emu, Some(1_440_000)); // 4 cm (2:1 preserved!)

        let figs1 = list_figures(&doc1, Some(rels)).unwrap();
        assert_eq!(figs1[0].descr.as_deref(), Some(r#"A & B <test> "alt""#));
        assert_eq!(figs1[0].cx_emu, Some(2_880_000));
        assert_eq!(figs1[0].cy_emu, Some(1_440_000));
        // Both <wp:extent> and <a:ext> updated synchronously
        assert_eq!(figs1[0].extent_spans.len(), 2);
        assert!(
            figs1[0]
                .extent_spans
                .iter()
                .all(|e| e.cx == 2_880_000 && e.cy == 1_440_000)
        );
        assert!(doc1.contains(r#"<asvg:svgBlip"#));

        // 2) Zero-touch short-circuit when identical properties are requested again!
        let (doc1_noop, rep1_noop) = patch_figure_properties(
            &doc1,
            Some(rels),
            &FigureSelector::Rid("rId5".to_string()), // matches SVG blip rId too!
            &FigurePropsUpdate {
                descr: Some(r#"A & B <test> "alt""#.to_string()),
                title: Some("Main Schematic".to_string()),
                width_cm: Some(8.0),
                wrap: Some(FigureWrapMode::Inline),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!rep1_noop.modified);
        assert_eq!(doc1_noop, doc1);

        // 3) Convert inline -> anchor (square, right) + resize exceeding portrait margin (25 cm -> clamped to 5_731_510 EMU)
        let (doc2, rep2) = patch_figure_properties(
            &doc1,
            Some(rels),
            &FigureSelector::Index(0),
            &FigurePropsUpdate {
                width_cm: Some(25.0),
                wrap: Some(FigureWrapMode::Square),
                h_align: Some(FigureHAlign::Right),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc2).unwrap();
        assert!(rep2.modified);
        assert!(rep2.wrap_updated);
        assert!(rep2.align_updated);
        assert!(rep2.resized);
        assert!(rep2.clamped_to_margin);
        assert_eq!(rep2.cx_emu, Some(5_731_510));
        assert_eq!(rep2.cy_emu, Some(2_865_755));
        assert_eq!(rep2.wrap_mode.as_deref(), Some("square"));
        assert_eq!(rep2.h_align.as_deref(), Some("right"));
        // SVG payload + docPr descr/title preserved + strict ECMA-376 CT_Anchor child order
        assert!(doc2.contains(r#"<asvg:svgBlip"#));
        assert!(doc2.contains(r#"title="Main Schematic""#));
        let p_simple = doc2.find("<wp:simplePos").unwrap();
        let p_pos_h = doc2.find("<wp:positionH").unwrap();
        let p_pos_v = doc2.find("<wp:positionV").unwrap();
        let p_ext = doc2.find("<wp:extent").unwrap();
        let p_eff = doc2.find("<wp:effectExtent").unwrap();
        let p_wrap = doc2.find("<wp:wrapSquare").unwrap();
        let p_docpr = doc2.find("<wp:docPr").unwrap();
        let p_cnv = doc2.find("<wp:cNvGraphicFramePr").unwrap();
        let p_graph = doc2.find("<a:graphic>").unwrap();
        assert!(p_simple < p_pos_h);
        assert!(p_pos_h < p_pos_v);
        assert!(p_pos_v < p_ext);
        assert!(p_ext < p_eff);
        assert!(p_eff < p_wrap);
        assert!(p_wrap < p_docpr);
        assert!(p_docpr < p_cnv);
        assert!(p_cnv < p_graph);

        // 4) Switch anchor wrap mode to `through` and align `left`
        let (doc3, rep3) = patch_figure_properties(
            &doc2,
            Some(rels),
            &FigureSelector::Index(0),
            &FigurePropsUpdate {
                wrap: Some(FigureWrapMode::Through),
                h_align: Some(FigureHAlign::Left),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc3).unwrap();
        assert!(rep3.modified);
        assert!(rep3.wrap_updated);
        assert!(rep3.align_updated);
        assert!(doc3.contains("<wp:wrapThrough"));
        assert!(doc3.contains("<wp:align>left</wp:align>"));

        // Zero-touch check on anchor
        let (doc3_noop, rep3_noop) = patch_figure_properties(
            &doc3,
            Some(rels),
            &FigureSelector::Index(0),
            &FigurePropsUpdate {
                wrap: Some(FigureWrapMode::Through),
                h_align: Some(FigureHAlign::Left),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!rep3_noop.modified);
        assert_eq!(doc3_noop, doc3);

        // 5) Convert anchor -> inline + scale=0.5 (aspect-preserving)
        let (doc4, rep4) = patch_figure_properties(
            &doc3,
            Some(rels),
            &FigureSelector::Index(0),
            &FigurePropsUpdate {
                wrap: Some(FigureWrapMode::Inline),
                scale: Some(0.5),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&doc4).unwrap();
        assert!(rep4.modified);
        assert!(rep4.wrap_updated);
        assert!(rep4.resized);
        assert_eq!(rep4.wrap_mode.as_deref(), Some("inline"));
        assert_eq!(rep4.cx_emu, Some(2_865_755));
        assert_eq!(rep4.cy_emu, Some(1_432_878));
        assert!(!doc4.contains("<wp:anchor"));
        assert!(doc4.contains("<wp:inline"));
        assert!(doc4.contains(r#"<asvg:svgBlip"#));
        assert!(doc4.contains(r#"title="Main Schematic""#));

        // 6) Resize via width_pt, width_in, height_cm, and allow_overflow=true
        let (doc5, rep5) = patch_figure_properties(
            &doc4,
            Some(rels),
            &FigureSelector::Index(1),
            &FigurePropsUpdate {
                width_pt: Some(144.0), // 2 inches = 1_828_800 EMU
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep5.resized);
        assert_eq!(rep5.cx_emu, Some(1_828_800));
        assert_eq!(rep5.cy_emu, Some(1_828_800));

        let (doc6, rep6) = patch_figure_properties(
            &doc5,
            Some(rels),
            &FigureSelector::Index(1),
            &FigurePropsUpdate {
                width_in: Some(10.0), // 9_144_000 EMU (> margin), allow_overflow=true
                allow_overflow: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!rep6.clamped_to_margin);
        assert_eq!(rep6.cx_emu, Some(9_144_000));

        let (_doc7, rep7) = patch_figure_properties(
            &doc6,
            Some(rels),
            &FigureSelector::Index(1),
            &FigurePropsUpdate {
                height_cm: Some(5.0), // 1_800_000 EMU
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep7.cx_emu, Some(1_800_000));
        assert_eq!(rep7.cy_emu, Some(1_800_000));
    }

    #[test]
    fn figure_audit_flags_missing_alt_text_and_margin_overflow_with_autofix() {
        let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_bytes.extend_from_slice(&2400u32.to_be_bytes());
        png_bytes.extend_from_slice(&1200u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);

        // Wide figure (20 cm = 7_200_000 EMU > 5_731_510 EMU printable width) without descr
        let wide_drawing = build_drawing_xml(
            "rId1",
            7_200_000,
            3_600_000,
            1,
            "WidePanel",
            None,
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );
        // Normal figure (10 cm = 3_600_000 EMU) with empty whitespace descr
        let ok_drawing = build_drawing_xml(
            "rId1",
            3_600_000,
            1_800_000,
            2,
            "NormalPanel",
            Some("   "),
            FigureWrapMode::Inline,
            FigureHAlign::Center,
        );

        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r>{wide}</w:r></w:p>"#,
                r#"<w:p><w:r>{ok}</w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
            wide = wide_drawing,
            ok = ok_drawing,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="t" Target="media/panel.png"/></Relationships>"#;

        // Basic FigureAuditOptions conversion reports structured fields + FIGURE_MARGIN_OVERFLOW
        let rep_legacy = audit_figures_with_opts(
            &doc,
            Some(rels),
            None,
            None,
            &FigureAuditExtendedOptions::from(&FigureAuditOptions {
                min_dpi: 300.0,
                require_opaque: false,
            }),
            |_| Some(png_bytes.as_slice()),
            |b| format!("len:{}", b.len()),
        )
        .unwrap();
        assert_eq!(rep_legacy.missing_alt_text_count, 2);
        assert_eq!(rep_legacy.margin_overflow_count, 1);
        assert!(rep_legacy.figures[0].margin_overflow);
        assert!(!rep_legacy.figures[1].margin_overflow);
        assert_eq!(rep_legacy.figures[0].actual_width_cm, Some(20.0));
        assert_eq!(rep_legacy.figures[0].printable_width_cm, Some(15.92));
        assert!(
            rep_legacy.figures[0]
                .issues
                .iter()
                .any(|i| i.code == "FIGURE_MARGIN_OVERFLOW"
                    && i.message.contains("20.00 cm")
                    && i.message.contains("15.92 cm"))
        );
        assert!(
            !rep_legacy.figures[1]
                .issues
                .iter()
                .any(|i| i.code == "FIGURE_MISSING_ALT_TEXT"),
            "legacy options keep FIGURE_MISSING_ALT_TEXT opt-in via audit_figures_with_opts"
        );

        // Extended audit emits FIGURE_MISSING_ALT_TEXT + FIGURE_MARGIN_OVERFLOW
        let rep_ext = audit_figures_with_opts(
            &doc,
            Some(rels),
            None,
            None,
            &FigureAuditExtendedOptions::default(),
            |_| Some(png_bytes.as_slice()),
            |b| format!("len:{}", b.len()),
        )
        .unwrap();
        assert_eq!(rep_ext.missing_alt_text_count, 2);
        assert_eq!(rep_ext.margin_overflow_count, 1);
        let codes0: Vec<&str> = rep_ext.figures[0]
            .issues
            .iter()
            .map(|i| i.code.as_str())
            .collect();
        assert!(codes0.contains(&"FIGURE_MISSING_ALT_TEXT"));
        assert!(codes0.contains(&"FIGURE_MARGIN_OVERFLOW"));

        // Auto-fix helper clamps only overflowing figure while preserving aspect ratio
        let (fixed_doc, fix_rep) = fix_figure_margin_overflows(&doc).unwrap();
        verify_well_formed_xml(&fixed_doc).unwrap();
        assert!(fix_rep.modified);
        assert_eq!(fix_rep.fixed_count, 1);
        assert_eq!(fix_rep.items[0].new_cx_emu, 5_731_510);
        assert_eq!(fix_rep.items[0].new_cy_emu, 2_865_755);

        // Second pass is a zero-touch no-op
        let (fixed_noop, fix_rep_noop) = fix_figure_margin_overflows(&fixed_doc).unwrap();
        assert!(!fix_rep_noop.modified);
        assert_eq!(fix_rep_noop.fixed_count, 0);
        assert_eq!(fixed_noop, fixed_doc);
    }

    #[test]
    fn caption_typography_keep_next_inline_align_name_dedup_and_cnvpr_id() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="微软雅黑" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/><w:basedOn w:val="Normal"/><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="20"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Georgia" w:eastAsia="黑体" w:hAnsi="Georgia"/><w:sz w:val="26"/></w:rPr><w:t>Anchor prose.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        // 1. Unique IDs (docPr != 0, pic:cNvPr != 0, docPr != pic:cNvPr) & name dedup
        let (id1, pic1) = next_drawing_ids_across_parts(&[doc]);
        assert!(id1 >= 1 && pic1 >= 1 && id1 != pic1);
        let name1 = deduplicate_drawing_name(&[doc], "plot");
        assert_eq!(name1, "plot");
        let drawing1 = build_drawing_xml(
            "rId4",
            3_600_000,
            1_800_000,
            id1 as u64,
            &name1,
            None,
            FigureWrapMode::Inline,
            FigureHAlign::Left,
        );
        assert!(!drawing1.contains(r#"id="0""#));
        assert!(drawing1.contains(&format!(r#"<wp:docPr id="{id1}" name="plot""#)));
        assert!(drawing1.contains(&format!(r#"<pic:cNvPr id="{pic1}" name="plot""#)));

        // 2. Inline h_align=Left + keepNext + Caption auto-resolve + Caption style fallback
        let opts1 = FigureInsertOptions {
            wrap: FigureWrapMode::Inline,
            h_align: FigureHAlign::Left,
            keep_with_caption: true,
            caption: FigureCaptionOptions {
                align: AlignKind::Center,
                ..Default::default()
            },
        };
        let (doc1, new_idx) = insert_figure_paragraph_with_opts(
            doc,
            &drawing1,
            Some("Fig. 1 | Inline left."),
            Some(0),
            Some(styles),
            &opts1,
        )
        .unwrap();
        assert_eq!(new_idx, 1);
        verify_well_formed_xml(&doc1).unwrap();
        let idx1 = DocumentIndex::parse(&doc1).unwrap();
        assert_eq!(idx1.paragraphs.len(), 3);
        let fig_p = idx1.paragraphs[1].span.slice(&doc1);
        assert!(fig_p.contains("<w:keepNext/>"), "{fig_p}");
        assert!(fig_p.contains(r#"<w:jc w:val="left"/>"#), "{fig_p}");
        let cap_p = idx1.paragraphs[2].span.slice(&doc1);
        assert!(cap_p.contains(r#"<w:pStyle w:val="Caption"/>"#), "{cap_p}");
        assert!(cap_p.contains(r#"<w:jc w:val="center"/>"#), "{cap_p}");
        // Inherited Arial 10pt (sz=20) from Caption style (overriding Georgia 13pt from anchor),
        // while keeping eastAsia="微软雅黑" from Normal->Caption chain over anchor's 黑体!
        assert!(cap_p.contains(r#"w:ascii="Arial""#), "{cap_p}");
        assert!(cap_p.contains(r#"<w:sz w:val="20"/>"#), "{cap_p}");

        // 3. Second drawing scans both docPr@id and pic:cNvPr@id + deduplicates name -> plot_2
        let (id2, pic2) = next_drawing_ids_across_parts(&[&doc1]);
        assert!(
            id2 > pic1 && pic2 > id2,
            "id2={id2} pic2={pic2} pic1={pic1}"
        );
        let name2 = deduplicate_drawing_name(&[&doc1], "plot");
        assert_eq!(name2, "plot_2");

        // 4. Explicit caption overrides + keep_with_caption=false + anchor fallback without styles.xml
        let drawing2 = build_drawing_xml(
            "rId5",
            3_600_000,
            1_800_000,
            id2 as u64,
            &name2,
            None,
            FigureWrapMode::Inline,
            FigureHAlign::Right,
        );
        let opts2 = FigureInsertOptions {
            wrap: FigureWrapMode::Inline,
            h_align: FigureHAlign::Right,
            keep_with_caption: false,
            caption: FigureCaptionOptions {
                align: AlignKind::Both,
                style_id: None,
                font: Some("Courier New".to_string()),
                east_asia: Some("仿宋".to_string()),
                size_half_pt: Some(18),
            },
        };
        let (doc2, _) = insert_figure_paragraph_with_opts(
            &doc1,
            &drawing2,
            Some("Fig. 2 | Explicit overrides."),
            Some(0),
            None,
            &opts2,
        )
        .unwrap();
        verify_well_formed_xml(&doc2).unwrap();
        let idx2 = DocumentIndex::parse(&doc2).unwrap();
        let fig2_p = idx2.paragraphs[1].span.slice(&doc2);
        assert!(!fig2_p.contains("<w:keepNext/>"), "{fig2_p}");
        assert!(fig2_p.contains(r#"<w:jc w:val="right"/>"#), "{fig2_p}");
        let cap2_p = idx2.paragraphs[2].span.slice(&doc2);
        assert!(cap2_p.contains(r#"<w:jc w:val="both"/>"#), "{cap2_p}");
        assert!(cap2_p.contains(r#"w:ascii="Courier New""#), "{cap2_p}");
        assert!(cap2_p.contains(r#"w:eastAsia="仿宋""#), "{cap2_p}");
        assert!(cap2_p.contains(r#"<w:sz w:val="18"/>"#), "{cap2_p}");
    }

    #[test]
    fn figure_append_ignores_sectpr_change_and_inline_sectpr() {
        let drawing = "<w:drawing><wp:inline/></w:drawing>";

        // 1. Trailing <w:sectPr> with <w:sectPrChange><w:sectPr> inserts before outer <w:sectPr>
        let doc_change = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/><w:sectPrChange w:id="5" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let (out_change, idx_change) = insert_figure_paragraph_with_opts(
            doc_change,
            drawing,
            Some("Fig. 1"),
            None,
            None,
            &FigureInsertOptions::default(),
        )
        .unwrap();
        assert_eq!(idx_change, 1);
        verify_well_formed_xml(&out_change).unwrap();
        let draw_pos = out_change.find("<w:drawing>").unwrap();
        let sect_pos = out_change.find(r#"<w:sectPr><w:pgSz w:w="11906""#).unwrap();
        assert!(draw_pos < sect_pos, "{out_change}");

        // 2. Inline <w:pPr><w:sectPr> with no trailing body <w:sectPr> inserts before </w:body>
        let doc_inline = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Sec 2</w:t></w:r></w:p></w:body></w:document>"#,
        );
        let (out_inline, idx_inline) = insert_figure_paragraph_with_opts(
            doc_inline,
            drawing,
            None,
            None,
            None,
            &FigureInsertOptions::default(),
        )
        .unwrap();
        assert_eq!(idx_inline, 2);
        verify_well_formed_xml(&out_inline).unwrap();
        let parsed = DocumentIndex::parse(&out_inline).unwrap();
        assert_eq!(parsed.paragraphs.len(), 3);
        assert!(
            parsed.paragraphs[2]
                .span
                .slice(&out_inline)
                .contains("<w:drawing>")
        );
    }

    #[test]
    fn content_type_and_rels_ignore_comments_and_expand_self_closing_roots() {
        let count_live_defaults = |xml: &str, target_ext: &str| -> usize {
            let mut reader = Reader::from_str(xml);
            let mut count = 0usize;
            loop {
                match reader.read_event().unwrap() {
                    Event::Eof => break,
                    Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "Default" => {
                        if e.attributes().flatten().any(|a| {
                            a.key.as_ref() == "Extension"
                                && decode_attr_lossy(&a).eq_ignore_ascii_case(target_ext)
                        }) {
                            count += 1;
                        }
                    }
                    _ => {}
                }
            }
            count
        };

        // 1. Commented <Override .../> and commented <Default .../> must be ignored
        let ct_commented = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Default Extension="xml" ContentType="application/xml"/>"#,
            r#"<!-- <Default Extension="png" ContentType="image/png"/><Override PartName="/word/custom.xml" ContentType="text/xml"/> -->"#,
            r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
            r#"</Types>"#,
        );
        let (ct_png, changed_png) =
            ensure_image_content_type(ct_commented, "png", "image/png").unwrap();
        assert!(changed_png);
        assert_eq!(count_live_defaults(&ct_png, "png"), 1, "{ct_png}");
        let live_png_pos = ct_png
            .find(r#"<Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml""#)
            .unwrap();
        assert!(live_png_pos > ct_png.find("-->").unwrap());

        // 2. Commented <Override/> without any live <Override> inserts before </Types>
        let ct_only_commented_override = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Default Extension="xml" ContentType="application/xml"/>"#,
            r#"<!-- <Override PartName="/word/custom.xml" ContentType="text/xml"/> </Types> -->"#,
            r#"</Types>"#,
        );
        let (ct_svg, changed_svg) = ensure_svg_content_type(ct_only_commented_override).unwrap();
        assert!(changed_svg);
        assert_eq!(count_live_defaults(&ct_svg, "svg"), 1, "{ct_svg}");

        // 3. Self-closing <Types .../> and <Relationships .../> expand cleanly
        let ct_self_closing = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#;
        let (ct_expanded, changed_expanded) = ensure_svg_content_type(ct_self_closing).unwrap();
        assert!(changed_expanded);
        assert_eq!(count_live_defaults(&ct_expanded, "svg"), 1, "{ct_expanded}");

        let rels_self_closing = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#;
        let (rels_expanded, rid) =
            append_image_relationship(rels_self_closing, "media/image1.png").unwrap();
        assert_eq!(rid, "rId1");
        verify_well_formed_xml(&rels_expanded).unwrap();
        assert!(rels_expanded.contains(r#"Target="media/image1.png""#));
    }

    #[test]
    fn svg_validation_rejects_malformed_trailing_xml_dtd_and_active_content() {
        // Clean SVG with nested elements parses cleanly.
        let clean = br#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><g><rect width="120" height="60" opacity="0.5"/><text x="5" y="15">OK</text></g></svg>"#;
        let info = read_image_info(clean).unwrap();
        assert_eq!(info.format, ImageFormat::Svg);
        assert_eq!(info.width_px, 120);
        assert_eq!(info.height_px, 60);

        // Malformed trailing XML (unclosed tag, mismatched end tag, extra trailing root).
        let unclosed =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="10" height="10"/>"#;
        assert!(
            matches!(read_image_info(unclosed), Err(ReviewError::Xml(_))),
            "unclosed SVG must be rejected"
        );
        let mismatched =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect/></g></svg>"#;
        assert!(
            matches!(read_image_info(mismatched), Err(ReviewError::Xml(_))),
            "mismatched closing tag must be rejected"
        );
        let trailing_root =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"/><extra/>"#;
        assert!(
            matches!(read_image_info(trailing_root), Err(ReviewError::Xml(_))),
            "trailing second root element must be rejected"
        );

        // DOCTYPE / DTD / entity declarations.
        let doctype = br#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"/>"#;
        let err_dtd = read_image_info(doctype).unwrap_err().to_string();
        assert!(err_dtd.contains("DOCTYPE"), "got: {err_dtd}");

        let entity_dtd = br#"<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><text>&xxe;</text></svg>"#;
        let err_entity = read_image_info(entity_dtd).unwrap_err().to_string();
        assert!(err_entity.contains("DOCTYPE"), "got: {err_entity}");

        // Active elements: <script> and <foreignObject> (case-insensitive / namespaced).
        let with_script = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><script>alert(1)</script></svg>"#;
        let err_script = read_image_info(with_script).unwrap_err().to_string();
        assert!(err_script.contains("<script>"), "got: {err_script}");

        let with_foreign = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><foreignObject width="10" height="10"/></svg>"#;
        let err_foreign = read_image_info(with_foreign).unwrap_err().to_string();
        assert!(
            err_foreign.contains("<foreignObject>"),
            "got: {err_foreign}"
        );

        // Event-handler on* attributes on root or descendant elements.
        let root_onload =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" onload="alert(1)"/>"#;
        let err_onload = read_image_info(root_onload).unwrap_err().to_string();
        assert!(err_onload.contains("onload"), "got: {err_onload}");

        let child_onclick = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="10" height="10" onclick="alert(1)"/></svg>"#;
        let err_onclick = read_image_info(child_onclick).unwrap_err().to_string();
        assert!(err_onclick.contains("onclick"), "got: {err_onclick}");
    }
}
