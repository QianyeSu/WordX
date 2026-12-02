use std::collections::HashMap;
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, escape_xml_attr, escape_xml_text,
    extract_editable_clusters, extract_para_style_template, space_preserve_attr,
    verify_well_formed_xml,
};

use crate::{EditOptions, ReviewError, TrackChangeBuilder};

const EMU_PER_INCH: f64 = 914_400.0;
const EMU_PER_CM: f64 = 360_000.0;
const DEFAULT_DPI: f64 = 96.0;
/// ~6.5 inches (standard printable text width on Letter/A4 with 1-inch margins).
const MAX_TEXTWIDTH_EMU: u64 = 5_943_600;
const IMAGE_REL_TYPE: &str =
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
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "svg" {
                    let mut width_px = None;
                    let mut height_px = None;
                    let mut viewbox = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.local_name().as_ref() {
                            "width" => width_px = parse_svg_length_px(&attr.value),
                            "height" => height_px = parse_svg_length_px(&attr.value),
                            "viewBox" | "viewbox" => viewbox = parse_svg_viewbox(&attr.value),
                            _ => {}
                        }
                    }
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
                    return Ok(Some(ImageInfo {
                        format: ImageFormat::Svg,
                        width_px: w.round().max(1.0) as u32,
                        height_px: h.round().max(1.0) as u32,
                    }));
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ReviewError::Xml(format!("invalid SVG XML: {e}")));
            }
            _ => {}
        }
    }
    Ok(None)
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

/// Audit thresholds controlling `audit_figures_with_sources`.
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
    if let Some(rest) = compact.strip_prefix("figure") {
        if rest.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty() {
            return format!("fig{}", rest.trim_start_matches('0').max("0"));
        }
    }
    if let Some(rest) = compact.strip_prefix("fig") {
        if rest.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty() {
            return format!("fig{}", rest.trim_start_matches('0').max("0"));
        }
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

/// Audits all DrawingML figures in `doc_xml` against embedded media bytes, optional
/// `--source-dir` SHA-256 candidates, minimum DPI, aspect ratio tolerance (3%), and PNG alpha channels.
pub fn audit_figures_with_sources<R, B, H>(
    doc_xml: &str,
    rels_xml: Option<&str>,
    source_dir_redacted: Option<String>,
    source_candidates: Option<&[SourceMediaCandidate]>,
    opts: &FigureAuditOptions,
    mut read_media: R,
    mut sha256_fn: H,
) -> Result<FigureAuditReport, ReviewError>
where
    R: FnMut(&str) -> Option<B>,
    B: AsRef<[u8]>,
    H: FnMut(&[u8]) -> String,
{
    let figures = list_figures(doc_xml, rels_xml)?;
    let mut entries = Vec::with_capacity(figures.len());
    let mut stale_count = 0usize;
    let mut low_dpi_count = 0usize;
    let mut alpha_count = 0usize;
    let mut distortion_count = 0usize;
    let mut total_issues = 0usize;

    for fig in figures {
        let mut issues = Vec::new();
        let width_in = fig.cx_emu.filter(|&v| v > 0).map(|v| v as f64 / 914_400.0);
        let height_in = fig.cy_emu.filter(|&v| v > 0).map(|v| v as f64 / 914_400.0);

        let media_bytes = fig.media_target.as_deref().and_then(&mut read_media);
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
            "behind" | "behind-text" | "behind_text" => Ok(Self::Behind),
            "in-front" | "in_front" | "infront" | "in-front-of-text" | "infrontoftext" => {
                Ok(Self::InFront)
            }
            other => Err(ReviewError::Edit(format!(
                "invalid wrap mode '{other}' (expected inline|top-bottom|square|tight|behind|in-front)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::TopBottom => "top-bottom",
            Self::Square => "square",
            Self::Tight => "tight",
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
/// (`(pg_w - mar_left - mar_right) * 635`), falling back to `MAX_TEXTWIDTH_EMU` if absent.
pub fn section_textwidth_emu(doc_xml: &str, target_para_idx: Option<usize>) -> u64 {
    let Ok(sections) = crate::layout::list_sections(doc_xml) else {
        return MAX_TEXTWIDTH_EMU;
    };
    let sect = match target_para_idx {
        Some(p_idx) => sections
            .iter()
            .find(|s| s.para_idx.is_none_or(|end_p| p_idx <= end_p))
            .or_else(|| sections.last()),
        None => sections
            .iter()
            .rev()
            .find(|s| s.is_body_trailing)
            .or_else(|| sections.last()),
    };
    let Some(sect) = sect else {
        return MAX_TEXTWIDTH_EMU;
    };
    let (Some(pg_w), Some(left), Some(right)) =
        (sect.width_twips, sect.margins.left, sect.margins.right)
    else {
        return MAX_TEXTWIDTH_EMU;
    };
    let usable_twips = pg_w.saturating_sub(left.saturating_add(right)) as u64;
    if usable_twips == 0 {
        MAX_TEXTWIDTH_EMU
    } else {
        usable_twips * 635
    }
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

/// Computes target `(cx_emu, cy_emu)` preserving image aspect ratio, clamping automatic
/// widths to `MAX_TEXTWIDTH_EMU`.
pub fn compute_target_emu(
    info: &ImageInfo,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
) -> (u64, u64) {
    compute_target_emu_with_max_width(info, width_cm, height_cm, MAX_TEXTWIDTH_EMU)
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

/// Parses `word/_rels/document.xml.rels` into `rId -> normalized archive path`.
pub fn parse_image_rels(rels_xml: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut reader = Reader::from_str(rels_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    let mut id = None;
                    let mut target = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "Id" => id = Some(attr.value.to_string()),
                            "Target" => target = Some(attr.value.to_string()),
                            _ => {}
                        }
                    }
                    if let (Some(rid), Some(t)) = (id, target) {
                        let norm = if let Some(stripped) = t.strip_prefix('/') {
                            stripped.to_string()
                        } else if t.starts_with("word/") {
                            t
                        } else {
                            format!("word/{t}")
                        };
                        map.insert(rid, norm);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

/// Lists all `<w:drawing>` figures in document order alongside their paragraph indices,
/// `r:embed` relationship IDs, resolved media paths, and EMU dimensions.
pub fn list_figures(
    doc_xml: &str,
    rels_xml: Option<&str>,
) -> Result<Vec<FigureEntry>, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let rels_map = rels_xml.map(parse_image_rels).unwrap_or_default();
    let mut figures = Vec::new();

    for (para_idx, para) in index.paragraphs.iter().enumerate() {
        let p_xml = para.span.slice(doc_xml);
        let mut reader = Reader::from_str(p_xml);
        reader.config_mut().trim_text(false);

        let mut drawing_depth = 0usize;
        let mut drawing_start = 0usize;
        let mut blip_rid: Option<String> = None;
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
                Event::Start(ref e) if e.name().as_ref() == "w:drawing" => {
                    if drawing_depth == 0 {
                        drawing_start = ev_start;
                        blip_rid = None;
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
                    } else if local.as_ref() == "docPr" && doc_pr_name.is_none() {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                "name" => {
                                    doc_pr_name = Some(attr.value.to_string());
                                }
                                "descr" => {
                                    doc_pr_descr = Some(attr.value.to_string());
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

/// Ensures `[Content_Types].xml` declares `<Default Extension="svg" ContentType="image/svg+xml"/>`.
pub fn ensure_svg_content_type(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    ensure_image_content_type(ct_xml, "svg", "image/svg+xml")
}

/// Ensures `[Content_Types].xml` declares `<Default Extension="..." ContentType="..."/>`.
pub fn ensure_image_content_type(
    ct_xml: &str,
    ext: &str,
    content_type: &str,
) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Default" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Extension" {
                            if attr.value.eq_ignore_ascii_case(ext) {
                                return Ok((ct_xml.to_string(), false));
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let tag = format!(
        r#"<Default Extension="{}" ContentType="{}"/>"#,
        escape_xml_attr(ext),
        escape_xml_attr(content_type)
    );
    let insert_idx = ct_xml
        .find("<Override")
        .or_else(|| ct_xml.rfind("</Types>"))
        .ok_or_else(|| ReviewError::Xml("missing </Types> in [Content_Types].xml".into()))?;
    let mut updated = String::with_capacity(ct_xml.len() + tag.len());
    updated.push_str(&ct_xml[..insert_idx]);
    updated.push_str(&tag);
    updated.push_str(&ct_xml[insert_idx..]);
    verify_well_formed_xml(&updated)?;
    Ok((updated, true))
}

/// Allocates a new `rId` and appends an image relationship to `word/_rels/document.xml.rels`.
pub fn append_image_relationship(
    rels_xml: &str,
    media_rel_target: &str,
) -> Result<(String, String), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    let mut max_id = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Id" {
                            if let Some(num) =
                                attr.value.strip_prefix("rId").and_then(|s| s.parse().ok())
                            {
                                max_id = max_id.max(num);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let rid = format!("rId{}", max_id + 1);
    let rel_tag = format!(
        r#"<Relationship Id="{}" Type="{IMAGE_REL_TYPE}" Target="{}"/>"#,
        escape_xml_attr(&rid),
        escape_xml_attr(media_rel_target)
    );
    let close_idx = rels_xml
        .rfind("</Relationships>")
        .ok_or_else(|| ReviewError::Xml("missing </Relationships>".into()))?;
    let mut updated = String::with_capacity(rels_xml.len() + rel_tag.len());
    updated.push_str(&rels_xml[..close_idx]);
    updated.push_str(&rel_tag);
    updated.push_str(&rels_xml[close_idx..]);
    verify_well_formed_xml(&updated)?;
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

/// Computes the next unused `<wp:docPr id="...">` integer across one or more XML parts
/// (such as `word/document.xml`, headers, and footers) to prevent cross-part ID collisions.
pub fn next_doc_pr_id_across_parts(xml_parts: &[&str]) -> u64 {
    let mut max_id = 0u64;
    for part_xml in xml_parts {
        let mut reader = Reader::from_str(part_xml);
        loop {
            match reader.read_event() {
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                    if e.local_name().as_ref() == "docPr" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "id" {
                                if let Ok(id) = attr.value.parse::<u64>() {
                                    max_id = max_id.max(id);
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
    max_id + 1
}

/// Computes the next unused `<wp:docPr id="...">` integer inside `document.xml`.
pub fn next_doc_pr_id(doc_xml: &str) -> u64 {
    next_doc_pr_id_across_parts(&[doc_xml])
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
    let doc_pr_and_graphic = format!(
        r#"<wp:docPr id="{doc_pr_id}" name="{esc_name}"{descr_attr}/><wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="{esc_name}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill>{blip_xml}<a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx_emu}" cy="{cy_emu}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic>"#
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
            let wrap_xml = match other {
                FigureWrapMode::Inline => unreachable!(),
                FigureWrapMode::TopBottom => "<wp:wrapTopAndBottom/>",
                FigureWrapMode::Square => r#"<wp:wrapSquare wrapText="bothSides"/>"#,
                FigureWrapMode::Tight => {
                    r#"<wp:wrapTight wrapText="bothSides"><wp:wrapPolygon edited="0"><wp:start x="0" y="0"/><wp:lineTo x="0" y="21600"/><wp:lineTo x="21600" y="21600"/><wp:lineTo x="21600" y="0"/><wp:lineTo x="0" y="0"/></wp:wrapPolygon></wp:wrapTight>"#
                }
                FigureWrapMode::Behind | FigureWrapMode::InFront => "<wp:wrapNone/>",
            };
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

/// Builds a self-contained `<w:drawing ...>` XML block with in-place namespace declarations
/// (`xmlns:wp`, `xmlns:a`, `xmlns:pic`, `xmlns:r`) so `<w:document>` root is never polluted.
pub fn build_inline_drawing_xml(
    rid: &str,
    cx_emu: u64,
    cy_emu: u64,
    doc_pr_id: u64,
    name: &str,
    descr: Option<&str>,
) -> String {
    build_drawing_xml(
        rid,
        cx_emu,
        cy_emu,
        doc_pr_id,
        name,
        descr,
        FigureWrapMode::Inline,
        FigureHAlign::Center,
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

/// Builds a self-contained `<w:drawing ...>` XML block for vector SVG graphics with optional PNG
/// fallback (`r:embed="{png_rid}"` + `<asvg:svgBlip r:embed="{svg_rid}"/>`). When `png_rid` is
/// `None`, emits SVG-only with `svg_rid` on both `<a:blip>` and `<asvg:svgBlip>`.
pub fn build_svg_drawing_xml(
    png_rid: Option<&str>,
    svg_rid: &str,
    cx_emu: u64,
    cy_emu: u64,
    doc_pr_id: u64,
    name: &str,
    descr: Option<&str>,
) -> String {
    build_svg_drawing_xml_with_wrap(
        png_rid,
        svg_rid,
        cx_emu,
        cy_emu,
        doc_pr_id,
        name,
        descr,
        FigureWrapMode::Inline,
        FigureHAlign::Center,
    )
}

fn find_blip_fill_src_rect_spans(drawing_xml: &str) -> Result<Vec<ByteSpan>, ReviewError> {
    let mut reader = Reader::from_str(drawing_xml);
    reader.config_mut().trim_text(false);

    let mut blip_fill_depth = 0usize;
    let mut src_rect_depth = 0usize;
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

/// Inserts a new centered paragraph containing an inline `<w:drawing>` after `after_para_idx`
/// (or appends at the end of `w:body` if `after_para_idx` is `None`).
pub fn insert_figure_paragraph(
    doc_xml: &str,
    drawing_xml: &str,
    caption: Option<&str>,
    after_para_idx: Option<usize>,
) -> Result<(String, usize), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let insert_offset = if let Some(idx) = after_para_idx {
        let para = index
            .paragraphs
            .get(idx)
            .ok_or_else(|| ReviewError::Edit(format!("paragraph index {idx} out of range")))?;
        para.span.end
    } else {
        doc_xml
            .rfind("<w:sectPr")
            .or_else(|| doc_xml.rfind("</w:body>"))
            .ok_or_else(|| ReviewError::Xml("missing <w:sectPr>/<w:body>".into()))?
    };

    let fig_para_xml =
        format!(r#"<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r>{drawing_xml}</w:r></w:p>"#);
    let cap_para_xml = if let Some(cap) = caption.filter(|c| !c.trim().is_empty()) {
        let run = RunBuilder::new(cap).build_xml();
        format!(r#"<w:p><w:pPr><w:jc w:val="left"/></w:pPr>{run}</w:p>"#)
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

fn figure_renumber_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"((?i:Extended\s+Data\s+|ED\s+|Supplementary\s+|Supp\.?\s+|SI\s+)|扩展数据\s*|拓展数据\s*|补充\s*|附)?((?i:Figures?|Figs?\.?)|图)(\s*)([Ss]?)(\d+)([a-zA-Z]?)",
        )
        .unwrap()
    })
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
    let fig_re = figure_renumber_regex();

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
        let clusters = extract_editable_clusters(doc_xml, para.span)?;

        for cluster in clusters {
            if cluster.runs.is_empty() {
                continue;
            }
            let hay = &cluster.combined_text;
            let mut local_edits: Vec<(usize, usize, String, String)> = Vec::new();
            for caps in fig_re.captures_iter(hay) {
                let full = caps.get(0).unwrap();
                let extra_prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let prefix = caps.get(2).unwrap().as_str();
                let space = caps.get(3).unwrap().as_str();
                let s_marker = caps.get(4).map(|m| m.as_str()).unwrap_or("");
                let num_match = caps.get(5).unwrap();
                let panel = caps.get(6).map(|m| m.as_str()).unwrap_or("");

                if !extra_prefix.is_empty() || !s_marker.is_empty() {
                    continue;
                }
                if prefix.chars().any(|c| !c.is_ascii()) {
                    if let Some(prev) = hay[..full.start()].chars().next_back() {
                        if matches!(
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
                        ) {
                            continue;
                        }
                    }
                } else if let Some(prev) = hay[..full.start()].chars().next_back() {
                    if prev.is_ascii_alphanumeric() || prev == '_' {
                        continue;
                    }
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

            let cluster_span = ByteSpan {
                start: cluster.runs.first().unwrap().run_span.start,
                end: cluster.runs.last().unwrap().run_span.end,
            };
            let base_rpr = cluster
                .runs
                .first()
                .and_then(|r| r.rpr_xml.clone())
                .unwrap_or_else(|| RunBuilder::from_style("", &style.run_style).build_rpr_xml());

            let (patch_span, replacement_xml) = if opts.track_changes {
                let mut xml = String::new();
                let mut last_reopen: Option<String> = None;
                let mut c = 0usize;
                for (s, e, before, after) in &local_edits {
                    if *s > c {
                        let seg = &hay[c..*s];
                        xml.push_str(&format!(
                            "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                            space_preserve_attr(seg),
                            escape_xml_text(seg)
                        ));
                    }
                    if cluster.ins_wrapper.is_some() {
                        xml.push_str("</w:ins>");
                    }
                    let del_run = format!(
                        "<w:r>{base_rpr}<w:delText{}>{}</w:delText></w:r>",
                        space_preserve_attr(before),
                        escape_xml_text(before)
                    );
                    xml.push_str(&tb.wrap_deletion(&del_run)?);
                    let ins_run = format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(after),
                        escape_xml_text(after)
                    );
                    xml.push_str(&tb.wrap_insertion(&ins_run)?);
                    if let Some(ref ins) = cluster.ins_wrapper {
                        let reopen =
                            crate::track::reopen_ins_tag_with_id(&ins.open_tag, tb.alloc_id());
                        xml.push_str(&reopen);
                        last_reopen = Some(reopen);
                    }
                    c = *e;
                }
                if c < hay.len() {
                    let tail = &hay[c..];
                    xml.push_str(&format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(tail),
                        escape_xml_text(tail)
                    ));
                    last_reopen = None;
                }
                let sp = crate::track::finalize_split_ins_patch(
                    cluster.ins_wrapper.as_ref(),
                    cluster_span.start,
                    cluster_span.end,
                    &mut xml,
                    last_reopen.as_deref(),
                );
                (sp, xml)
            } else {
                let mut new_text = String::with_capacity(hay.len());
                let mut cursor = 0usize;
                for (s, e, _, after) in &local_edits {
                    new_text.push_str(&hay[cursor..*s]);
                    new_text.push_str(after);
                    cursor = *e;
                }
                new_text.push_str(&hay[cursor..]);
                (
                    cluster_span,
                    format!(
                        "<w:r>{base_rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(&new_text),
                        escape_xml_text(&new_text)
                    ),
                )
            };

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

        let (cx, cy) = compute_target_emu(&info, Some(10.0), None);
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
        let drawing = build_inline_drawing_xml(&rid, 3_600_000, 1_800_000, 1, "Fig1", Some("desc"));
        let (doc2, p_idx) =
            insert_figure_paragraph(doc, &drawing, Some("Figure 1 | Test."), Some(0)).unwrap();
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

        let drawing_fb = build_svg_drawing_xml(
            Some("rId4"),
            "rId5",
            3_600_000,
            1_800_000,
            1,
            "VectorFig1",
            Some("Vector chart"),
        );
        verify_well_formed_xml(&drawing_fb).unwrap();
        assert!(drawing_fb.contains(r#"<a:blip r:embed="rId4">"#));
        assert!(drawing_fb.contains(r#"uri="{96DAC541-7B7A-43D3-8B79-37D633B846F1}""#));
        assert!(drawing_fb.contains(
            r#"<asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="rId5"/>"#
        ));

        let drawing_only =
            build_svg_drawing_xml(None, "rId5", 3_600_000, 1_800_000, 2, "SvgOnly", None);
        verify_well_formed_xml(&drawing_only).unwrap();
        assert!(drawing_only.contains(r#"<a:blip r:embed="rId5">"#));
        assert!(drawing_only.contains(r#"<asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="rId5"/>"#));

        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Intro.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId4" Type="t" Target="media/image1.png"/><Relationship Id="rId5" Type="t" Target="media/image2.svg"/></Relationships>"#;
        let (doc2, _) =
            insert_figure_paragraph(doc, &drawing_fb, Some("Fig. 1 | Vector."), Some(0)).unwrap();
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

        // Missing pgSz/pgMar falls back cleanly to MAX_TEXTWIDTH_EMU
        let bare = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>X</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        assert_eq!(section_textwidth_emu(bare, Some(0)), MAX_TEXTWIDTH_EMU);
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

        let rep = audit_figures_with_sources(
            doc,
            Some(rels),
            Some("~/figs".to_string()),
            Some(&cands),
            &FigureAuditOptions {
                min_dpi: 300.0,
                require_opaque: true,
            },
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

        let rep_borrowed = audit_figures_with_sources(
            doc,
            Some(rels),
            Some("~/figs".to_string()),
            Some(&cands),
            &FigureAuditOptions {
                min_dpi: 300.0,
                require_opaque: true,
            },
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
}
