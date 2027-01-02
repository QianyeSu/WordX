use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_review::format::inspect_formatting_with_settings;
use wordx_review::format::{parse_space_pt, resolve_scope};
use wordx_review::layout::list_sections_with_settings;
use wordx_review::numbering::sync_heading_numbering_fonts;
use wordx_review::{
    AlignKind, BibParaHardeningOptions, BibParaHardeningReport, CleanOutlineReport,
    CleanUnusedFontsReport, DocGridKind, FontTableAuditReport, FormatPreset, FormatReport,
    FormatTrackOptions, HardenBibliographyStyleOptions, HardenBibliographyStyleReport,
    HardenTocStylesOptions, HardenTocStylesReport, HeaderFooterKind, HeaderFooterListReport,
    HeaderFooterSlot, IndentSpec, LineNumberMode, LineNumberStyleSpec, LineSpacingSpec,
    MathFormatOptions, MathFormatReport, OrientationKind, PageBorderResult, PageBorderSpec,
    PageBorderStyle, PageLayoutSpec, PageNumberFormat, PaperKind, ParaFormatSpec, ParaScope,
    ParaSelector, ScopeQuery, SectionBreakKind, SetHeaderFooterResult, SetHeaderFooterSpec,
    StyleDef, StyleSpec, TextFormatSpec, TocInsertOptions, TocKind, UnlinkHeaderFooterResult,
    WatermarkResult, WatermarkSpec, apply_paragraph_style, apply_watermark, audit_font_table,
    clean_stray_outline_levels, clean_unused_fonts_in_font_table,
    clear_direct_formatting_for_indices, create_or_update_style, default_minimal_styles_xml,
    ensure_styles_in_content_types, ensure_styles_in_rels, format_math_in_scope,
    format_para_with_clear_tabs_tracked, format_preset_with_track, format_text_with_track,
    harden_bibliography_paragraphs_with_opts, harden_bibliography_styles, harden_toc_styles,
    insert_or_refresh_toc_field_with_opts, insert_section_break, list_headers_footers,
    list_sections, list_styles, normalize_color, parse_font_size_pt, parse_length_twips,
    parse_toc_level_range, replace_font_in_font_table, replace_font_in_xml, resolve_style_id,
    set_header_footer, set_page_border, set_section_page_numbers, sync_line_number_character_style,
    unlink_header_footer, update_section_layout_with_track, wrap_range_as_landscape_section,
};
use wordx_span::DocumentIndex;
use wordx_span::settings::{
    parse_compatibility_mode, parse_even_and_odd_headers, parse_mirror_margins,
    set_even_and_odd_headers, set_mirror_margins, upgrade_compatibility_mode_in_settings,
};

use crate::commands::{CommitOptions, commit_package, parse_range};
use crate::doc_cmds::ensure_settings_part_registered;
use crate::figure_cmds::enable_update_fields_in_settings;
use crate::output::{
    WriteHashes, emit_write_json, emit_write_json_with_hashes, escape_terminal_text,
};

#[allow(clippy::too_many_arguments)]
fn resolve_format_scope(
    doc_xml: &str,
    styles_xml: Option<&str>,
    idx: &DocumentIndex,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
) -> Result<ParaScope, String> {
    let has_scope_query = !scope_query.is_empty();
    let flags = [all, range.is_some(), anchor.is_some(), has_scope_query]
        .into_iter()
        .filter(|b| *b)
        .count();
    if flags == 0 {
        return Err(
            "must specify one scope: --all, --range, --para, --anchor, --section, --style, --contains, --body-only, --headings-only, or --tables-only".to_string(),
        );
    }
    if flags > 1 {
        return Err(
            "specify only one scope among --all, --range, --anchor, and scope filters (--para/--section/--style/--contains/--body-only/--headings-only/--tables-only)".to_string(),
        );
    }
    if all {
        Ok(ParaScope::All { include_tables })
    } else if let Some(r) = range {
        let (s, e) = parse_range(Some(r), idx.paragraphs.len())?;
        Ok(ParaScope::Range(s, e))
    } else if let Some(a) = anchor {
        let sel = ParaSelector::from_args(None, Some(a)).map_err(|e| e.to_string())?;
        Ok(ParaScope::Single(sel))
    } else {
        scope_query
            .to_para_scope(doc_xml, styles_xml, idx)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "empty scope filter".to_string())
    }
}

#[cfg(test)]
fn scope_query_from_para_style(para: Option<&str>, style: Option<&str>) -> ScopeQuery {
    ScopeQuery {
        paras: para.map(|p| vec![p.to_string()]).unwrap_or_default(),
        style: style.map(str::to_string),
        ..Default::default()
    }
}

pub fn build_para_scope(
    total: usize,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    style: Option<&str>,
) -> Result<ParaScope, String> {
    let flags = [
        all,
        range.is_some(),
        para.is_some() || anchor.is_some(),
        style.is_some(),
    ]
    .into_iter()
    .filter(|b| *b)
    .count();

    if flags == 0 {
        return Err(
            "must specify one scope: --all, --range, --para, --anchor, or --style".to_string(),
        );
    }
    if flags > 1 {
        return Err(
            "specify only one scope among --all, --range, --para/--anchor, and --style".to_string(),
        );
    }

    if all {
        Ok(ParaScope::All { include_tables })
    } else if let Some(r) = range {
        let (s, e) = parse_range(Some(r), total)?;
        Ok(ParaScope::Range(s, e))
    } else if let Some(st) = style {
        Ok(ParaScope::Style(st.to_string()))
    } else if let (Some(p), None) = (para, anchor) {
        if p.contains(',') {
            let mut selectors = Vec::new();
            for part in p.split(',') {
                let tok = part.trim();
                if tok.is_empty() {
                    return Err(format!("invalid empty selector in --para list '{p}'"));
                }
                selectors
                    .push(ParaSelector::from_args(Some(tok), None).map_err(|e| e.to_string())?);
            }
            if selectors.is_empty() {
                return Err(format!("invalid empty --para list '{p}'"));
            }
            Ok(ParaScope::List(selectors))
        } else {
            let sel = ParaSelector::from_args(Some(p), None).map_err(|e| e.to_string())?;
            Ok(ParaScope::Single(sel))
        }
    } else {
        let sel = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        Ok(ParaScope::Single(sel))
    }
}

pub fn cmd_format_inspect_with_scope(
    path: &Path,
    range: Option<&str>,
    scope_query: &ScopeQuery,
    json_out: bool,
) -> Result<(), String> {
    if range.is_some() && !scope_query.is_empty() {
        return Err(
            "specify either --range or scope filters (--para/--section/--style/--contains/--body-only/--headings-only/--tables-only), not both"
                .to_string(),
        );
    }
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = pkg.read_part_string("word/styles.xml").ok();
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let range_tuple = if range.is_some() {
        Some(parse_range(range, idx.paragraphs.len())?)
    } else {
        None
    };

    let mut rep =
        inspect_formatting_with_settings(&doc_xml, settings_xml.as_deref(), &idx, range_tuple)
            .map_err(|e| e.to_string())?;
    if !scope_query.is_empty() {
        let target_set: BTreeSet<usize> = scope_query
            .resolve(&doc_xml, styles_xml.as_deref(), &idx)
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        rep.paragraphs.retain(|p| target_set.contains(&p.index));
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        if let Some(pg) = &rep.page_layout {
            println!(
                "Page: w={:?} h={:?} orient={} margins(T/B/L/R/gutter)={:?}/{:?}/{:?}/{:?}/{:?} twips mirrorMargins={} evenAndOddHeaders={} lineNums={:?} docGrid={:?} linePitch={:?} charSpace={:?}",
                pg.width_twips,
                pg.height_twips,
                pg.orientation,
                pg.margin_top_twips,
                pg.margin_bottom_twips,
                pg.margin_left_twips,
                pg.margin_right_twips,
                pg.margin_gutter_twips,
                rep.mirror_margins.unwrap_or(false),
                rep.even_and_odd_headers.unwrap_or(false),
                pg.line_numbers,
                pg.doc_grid_type,
                pg.doc_grid_line_pitch,
                pg.doc_grid_char_space
            );
        }
        if !rep.sections.is_empty() {
            println!(
                "Sections ({}): mirrorMargins={} evenAndOddHeaders={}",
                rep.sections.len(),
                rep.mirror_margins.unwrap_or(false),
                rep.even_and_odd_headers.unwrap_or(false),
            );
            for s in &rep.sections {
                println!(
                    "  [section {} | {} | para={:?}] orient={} size={:?}x{:?} margins(T/B/L/R/gutter)={:?}/{:?}/{:?}/{:?}/{:?} twips titlePg={}",
                    s.index,
                    if s.is_body_trailing { "body" } else { "inline" },
                    s.para_idx,
                    s.orientation,
                    s.width_twips,
                    s.height_twips,
                    s.margins.top,
                    s.margins.bottom,
                    s.margins.left,
                    s.margins.right,
                    s.margins.gutter,
                    s.title_pg,
                );
            }
        }
        let safe_fonts: BTreeMap<String, usize> = rep
            .font_counts
            .iter()
            .map(|(k, v)| (escape_terminal_text(k).into_owned(), *v))
            .collect();
        let safe_colors: BTreeMap<String, usize> = rep
            .color_counts
            .iter()
            .map(|(k, v)| (escape_terminal_text(k).into_owned(), *v))
            .collect();
        println!("Fonts: {safe_fonts:?}");
        println!("Sizes (pt): {:?}", rep.size_pt_counts);
        println!("Colors: {safe_colors:?}");
        for p in rep.paragraphs.iter().take(30) {
            println!(
                "  [p{}] style={:?} align={:?} line={:?}({:?}) ind={:?} fonts={:?} sizes={:?} colors={:?}",
                p.index,
                p.style.as_deref().map(escape_terminal_text),
                p.align.as_deref().map(escape_terminal_text),
                p.line,
                p.line_rule.as_deref().map(escape_terminal_text),
                p.first_line,
                p.fonts
                    .iter()
                    .map(|f| escape_terminal_text(f))
                    .collect::<Vec<_>>(),
                p.sizes_pt,
                p.colors
                    .iter()
                    .map(|c| escape_terminal_text(c))
                    .collect::<Vec<_>>()
            );
        }
        if rep.paragraphs.len() > 30 {
            println!(
                "  ... ({} more paragraphs; pass --range or --json)",
                rep.paragraphs.len() - 30
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Parses a tri-state boolean CLI value (`true|1|yes|on` -> `Some(true)`, `false|0|no|off` -> `Some(false)`, `clear|none|unset` -> `None`).
pub fn parse_tri_bool(raw: &str) -> Result<Option<bool>, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "clear" | "none" | "unset" => Ok(None),
        "true" | "1" | "yes" | "on" => Ok(Some(true)),
        "false" | "0" | "no" | "off" => Ok(Some(false)),
        other => Err(format!(
            "invalid tri-state boolean '{other}' (expected true|false|clear)"
        )),
    }
}

/// Parses an outline level option (`0..=9`, `body` -> `Some(9)`, or `clear|none|unset` -> `None`).
pub fn parse_outline_level_opt(raw: &str) -> Result<Option<u8>, String> {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "clear" | "none" | "unset" => Ok(None),
        "body" | "body-text" | "bodytext" => Ok(Some(9)),
        _ => {
            let v = low.parse::<u8>().map_err(|_| {
                format!("invalid outline level '{raw}' (expected 0..=9, body, or clear)")
            })?;
            if v > 9 {
                return Err(format!(
                    "invalid outline level '{v}' (expected 0..=9, where 9 marks body text)"
                ));
            }
            Ok(Some(v))
        }
    }
}

pub fn parse_replace_font_spec(raw: &str) -> Result<(String, String), String> {
    let Some((from, to)) = raw.split_once('=') else {
        return Err(format!(
            "invalid --replace-font '{raw}' (expected 'FROM=TO')"
        ));
    };
    if from.trim().is_empty() || to.trim().is_empty() {
        return Err(format!(
            "invalid --replace-font '{raw}' (both FROM and TO must be non-empty)"
        ));
    }
    Ok((from.to_string(), to.to_string()))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ReplaceFontDocReport {
    pub from: String,
    pub to: String,
    pub parts_updated: usize,
    pub total_replacements: usize,
    pub total_attrs_updated: usize,
    pub font_table_replacements: usize,
    pub font_table_duplicates_removed: usize,
    pub updated_parts: Vec<String>,
    pub dry_run: bool,
    pub destination: Option<String>,
}

fn is_replace_font_xml_part(part: &str) -> bool {
    matches!(
        part,
        "word/document.xml"
            | "word/styles.xml"
            | "word/footnotes.xml"
            | "word/endnotes.xml"
            | "word/numbering.xml"
            | "word/comments.xml"
    ) || ((part.starts_with("word/header") || part.starts_with("word/footer"))
        && part.ends_with(".xml"))
}

pub fn apply_replace_font(
    pkg: &mut DocxPackage,
    from: &str,
    to: &str,
    dry_run: bool,
) -> Result<ReplaceFontDocReport, String> {
    if from.trim().is_empty() || to.trim().is_empty() {
        return Err("both source font 'from' and target font 'to' must be non-empty".to_string());
    }
    let mut target_parts: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|p| is_replace_font_xml_part(p))
        .collect();
    target_parts.sort();

    let mut report = ReplaceFontDocReport {
        from: from.to_string(),
        to: to.to_string(),
        dry_run,
        ..Default::default()
    };

    for part in target_parts {
        let xml = pkg.read_part_string(&part).map_err(|e| e.to_string())?;
        let (updated, rep) =
            replace_font_in_xml(&xml, from, to).map_err(|e| format!("{part}: {e}"))?;
        if rep.replacements > 0 && updated != xml {
            report.parts_updated += 1;
            report.total_replacements += rep.replacements;
            report.total_attrs_updated += rep.attrs_updated;
            report.updated_parts.push(part.clone());
            if !dry_run {
                pkg.set_part_string(&part, &updated);
            }
        }
    }

    if pkg.has_part("word/fontTable.xml") {
        let ft_xml = pkg
            .read_part_string("word/fontTable.xml")
            .map_err(|e| e.to_string())?;
        let (updated_ft, rep) = replace_font_in_font_table(&ft_xml, from, to)
            .map_err(|e| format!("word/fontTable.xml: {e}"))?;
        if rep.replacements > 0 && updated_ft != ft_xml {
            report.parts_updated += 1;
            report.total_replacements += rep.replacements;
            report.total_attrs_updated += rep.attrs_updated;
            report.font_table_replacements = rep.replacements;
            report.font_table_duplicates_removed = rep.fonts_removed_duplicate;
            report.updated_parts.push("word/fontTable.xml".to_string());
            if !dry_run {
                pkg.set_part_string("word/fontTable.xml", &updated_ft);
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_format_text_with_opts(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    style: Option<&str>,
    font: Option<&str>,
    east_asia: Option<&str>,
    size: Option<&str>,
    color: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    caps: Option<&str>,
    underline: Option<&str>,
    highlight: Option<&str>,
    clear_char_spacing: bool,
    sync_numbering: bool,
    replace_font: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if para.is_some() && style.is_some() {
        return Err(
            "specify only one scope among --all, --range, --para/--anchor, and --style".to_string(),
        );
    }
    let scope_query = scope_query_from_para_style(para, style);
    cmd_format_text_with_scope(
        input,
        output,
        all,
        include_tables,
        range,
        anchor,
        &scope_query,
        font,
        east_asia,
        size,
        color,
        bold,
        italic,
        caps,
        underline,
        highlight,
        clear_char_spacing,
        sync_numbering,
        replace_font,
        commit,
        json_out,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_format_text_with_scope(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
    font: Option<&str>,
    east_asia: Option<&str>,
    size: Option<&str>,
    color: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    caps: Option<&str>,
    underline: Option<&str>,
    highlight: Option<&str>,
    clear_char_spacing: bool,
    sync_numbering: bool,
    replace_font: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_format_text_with_scope_and_track(
        input,
        output,
        all,
        include_tables,
        range,
        anchor,
        scope_query,
        font,
        east_asia,
        size,
        color,
        bold,
        italic,
        caps,
        underline,
        highlight,
        clear_char_spacing,
        sync_numbering,
        replace_font,
        None,
        commit,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_text_with_scope_and_track(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
    font: Option<&str>,
    east_asia: Option<&str>,
    size: Option<&str>,
    color: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    caps: Option<&str>,
    underline: Option<&str>,
    highlight: Option<&str>,
    clear_char_spacing: bool,
    sync_numbering: bool,
    replace_font: Option<&str>,
    track: Option<&FormatTrackOptions>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    if let Some(rf_spec) = replace_font {
        let has_other_text_flags = all
            || include_tables
            || range.is_some()
            || anchor.is_some()
            || !scope_query.is_empty()
            || font.is_some()
            || east_asia.is_some()
            || size.is_some()
            || color.is_some()
            || bold.is_some()
            || italic.is_some()
            || caps.is_some()
            || underline.is_some()
            || highlight.is_some()
            || clear_char_spacing
            || sync_numbering;
        if has_other_text_flags {
            return Err(
                "--replace-font operates package-wide and cannot be combined with scope or run-formatting flags"
                    .to_string(),
            );
        }
        let (from, to) = parse_replace_font_spec(rf_spec)?;
        let has_if_match = commit.expected_sha256.is_some();
        let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
        let mut rep = apply_replace_font(&mut pkg, &from, &to, dry_run && !commit.diff)?;
        rep.dry_run = dry_run;
        let save_rep = if rep.parts_updated > 0 || output.is_some() || has_if_match {
            commit_package(&mut pkg, input, dest, false, commit)?
        } else {
            None
        };
        let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
        rep.destination = save_rep.map(|sr| sr.destination.display().to_string());
        if json_out {
            emit_write_json_with_hashes(&rep, &hashes)?;
        } else if let Some(ref d) = rep.destination {
            println!(
                "[OK] Replaced font '{}' -> '{}' ({} element(s), {} attr(s) across {} part(s)) -> {}",
                escape_terminal_text(&rep.from),
                escape_terminal_text(&rep.to),
                rep.total_replacements,
                rep.total_attrs_updated,
                rep.parts_updated,
                escape_terminal_text(d)
            );
        } else if dry_run {
            println!(
                "[DRY-RUN] Would replace font '{}' -> '{}' ({} element(s), {} attr(s) across {} part(s)).",
                escape_terminal_text(&rep.from),
                escape_terminal_text(&rep.to),
                rep.total_replacements,
                rep.total_attrs_updated,
                rep.parts_updated
            );
        } else {
            println!(
                "[OK] Font '{}' not found (0 replacement(s), document unchanged).",
                escape_terminal_text(&rep.from)
            );
        }
        return Ok(());
    }
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = pkg.read_part_string("word/styles.xml").ok();
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let scope = resolve_format_scope(
        &doc_xml,
        styles_xml.as_deref(),
        &idx,
        all,
        include_tables,
        range,
        anchor,
        scope_query,
    )?;
    let target_paras = resolve_scope(&idx, &scope).map_err(|e| e.to_string())?;

    let spec = TextFormatSpec {
        font: font.map(|s| s.to_string()),
        east_asia: east_asia.map(|s| s.to_string()),
        size_pt: size
            .map(parse_font_size_pt)
            .transpose()
            .map_err(|e| e.to_string())?,
        color: color
            .map(normalize_color)
            .transpose()
            .map_err(|e| e.to_string())?,
        bold,
        italic,
        caps: caps.map(parse_tri_bool).transpose()?,
        underline: underline.map(|u| {
            let low = u.trim().to_ascii_lowercase();
            if low == "none" || low == "off" {
                None
            } else {
                Some(u.to_string())
            }
        }),
        highlight: highlight.map(|h| {
            let low = h.trim().to_ascii_lowercase();
            if low == "none" || low == "off" {
                None
            } else {
                Some(h.to_string())
            }
        }),
        clear_char_spacing,
    };

    let (updated, rep) =
        format_text_with_track(&doc_xml, &idx, &scope, &spec, track).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let mut synced_levels = 0usize;
    if sync_numbering && pkg.has_part("word/numbering.xml") {
        let numbering_xml = pkg
            .read_part_string("word/numbering.xml")
            .map_err(|e| e.to_string())?;
        let (updated_nxml, sync_rep) = sync_heading_numbering_fonts(
            &updated,
            &numbering_xml,
            styles_xml.as_deref(),
            &target_paras,
            scope_query.style.as_deref(),
            &spec,
        )
        .map_err(|e| e.to_string())?;
        if sync_rep.levels_updated > 0 {
            pkg.set_part_string("word/numbering.xml", &updated_nxml);
            synced_levels = sync_rep.levels_updated;
        }
    }

    let has_track_changes = track.is_some() && rep.items_updated > 0;
    let save_rep = commit_package(&mut pkg, input, dest, has_track_changes, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        let sync_note = if synced_levels > 0 {
            format!(" (synced {synced_levels} numbering level(s))")
        } else {
            String::new()
        };
        println!(
            "[OK] Formatted {} text run(s){} -> {}",
            rep.items_updated,
            sync_note,
            escape_terminal_text(&sr.destination.display().to_string())
        );
    } else {
        println!("[DRY-RUN] Would format {} text run(s).", rep.items_updated);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_format_para(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    style: Option<&str>,
    align: Option<&str>,
    line_spacing: Option<&str>,
    space_before: Option<&str>,
    space_after: Option<&str>,
    first_line: Option<&str>,
    hanging: Option<&str>,
    left_indent: Option<&str>,
    right_indent: Option<&str>,
    set_style: Option<&str>,
    keep_next: Option<bool>,
    keep_lines: Option<bool>,
    page_break_before: Option<bool>,
    widow_control: Option<bool>,
    auto_space_cjk: Option<bool>,
    kinsoku: Option<bool>,
    overflow_punct: Option<bool>,
    bidi: Option<bool>,
    suppress_line_numbers: Option<bool>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_format_para_with_opts(
        input,
        output,
        all,
        include_tables,
        range,
        para,
        anchor,
        style,
        align,
        line_spacing,
        space_before,
        space_after,
        first_line,
        hanging,
        left_indent,
        right_indent,
        set_style,
        keep_next,
        keep_lines,
        page_break_before,
        widow_control,
        auto_space_cjk,
        kinsoku,
        overflow_punct,
        bidi,
        suppress_line_numbers,
        None,
        commit,
        json_out,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_format_para_with_opts(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    style: Option<&str>,
    align: Option<&str>,
    line_spacing: Option<&str>,
    space_before: Option<&str>,
    space_after: Option<&str>,
    first_line: Option<&str>,
    hanging: Option<&str>,
    left_indent: Option<&str>,
    right_indent: Option<&str>,
    set_style: Option<&str>,
    keep_next: Option<bool>,
    keep_lines: Option<bool>,
    page_break_before: Option<bool>,
    widow_control: Option<bool>,
    auto_space_cjk: Option<bool>,
    kinsoku: Option<bool>,
    overflow_punct: Option<bool>,
    bidi: Option<bool>,
    suppress_line_numbers: Option<bool>,
    outline_lvl: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if para.is_some() && style.is_some() {
        return Err(
            "specify only one scope among --all, --range, --para/--anchor, and --style".to_string(),
        );
    }
    let scope_query = scope_query_from_para_style(para, style);
    cmd_format_para_with_scope(
        input,
        output,
        all,
        include_tables,
        range,
        anchor,
        &scope_query,
        align,
        line_spacing,
        space_before,
        space_after,
        first_line,
        hanging,
        left_indent,
        right_indent,
        set_style,
        keep_next,
        keep_lines,
        page_break_before,
        widow_control,
        auto_space_cjk,
        kinsoku,
        overflow_punct,
        bidi,
        suppress_line_numbers,
        outline_lvl,
        false,
        commit,
        json_out,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_format_para_with_scope(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
    align: Option<&str>,
    line_spacing: Option<&str>,
    space_before: Option<&str>,
    space_after: Option<&str>,
    first_line: Option<&str>,
    hanging: Option<&str>,
    left_indent: Option<&str>,
    right_indent: Option<&str>,
    set_style: Option<&str>,
    keep_next: Option<bool>,
    keep_lines: Option<bool>,
    page_break_before: Option<bool>,
    widow_control: Option<bool>,
    auto_space_cjk: Option<bool>,
    kinsoku: Option<bool>,
    overflow_punct: Option<bool>,
    bidi: Option<bool>,
    suppress_line_numbers: Option<bool>,
    outline_lvl: Option<&str>,
    clear_tabs: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_format_para_with_scope_and_track(
        input,
        output,
        all,
        include_tables,
        range,
        anchor,
        scope_query,
        align,
        line_spacing,
        space_before,
        space_after,
        first_line,
        hanging,
        left_indent,
        right_indent,
        set_style,
        keep_next,
        keep_lines,
        page_break_before,
        widow_control,
        auto_space_cjk,
        kinsoku,
        overflow_punct,
        bidi,
        suppress_line_numbers,
        outline_lvl,
        clear_tabs,
        None,
        commit,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_para_with_scope_and_track(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
    align: Option<&str>,
    line_spacing: Option<&str>,
    space_before: Option<&str>,
    space_after: Option<&str>,
    first_line: Option<&str>,
    hanging: Option<&str>,
    left_indent: Option<&str>,
    right_indent: Option<&str>,
    set_style: Option<&str>,
    keep_next: Option<bool>,
    keep_lines: Option<bool>,
    page_break_before: Option<bool>,
    widow_control: Option<bool>,
    auto_space_cjk: Option<bool>,
    kinsoku: Option<bool>,
    overflow_punct: Option<bool>,
    bidi: Option<bool>,
    suppress_line_numbers: Option<bool>,
    outline_lvl: Option<&str>,
    clear_tabs: bool,
    track: Option<&FormatTrackOptions>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = pkg.read_part_string("word/styles.xml").ok();
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let scope = resolve_format_scope(
        &doc_xml,
        styles_xml.as_deref(),
        &idx,
        all,
        include_tables,
        range,
        anchor,
        scope_query,
    )?;

    let spec = ParaFormatSpec {
        align: align
            .map(AlignKind::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        line_spacing: line_spacing
            .map(LineSpacingSpec::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        space_before_pt: space_before
            .map(parse_space_pt)
            .transpose()
            .map_err(|e| e.to_string())?,
        space_after_pt: space_after
            .map(parse_space_pt)
            .transpose()
            .map_err(|e| e.to_string())?,
        first_line: first_line
            .map(IndentSpec::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        hanging: hanging
            .map(IndentSpec::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        left_indent: left_indent
            .map(IndentSpec::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        right_indent: right_indent
            .map(IndentSpec::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        set_style: set_style.map(|s| s.to_string()),
        keep_next,
        keep_lines,
        page_break_before,
        widow_control,
        auto_space_cjk,
        kinsoku,
        overflow_punct,
        bidi,
        suppress_line_numbers,
        outline_lvl: outline_lvl.map(parse_outline_level_opt).transpose()?,
    };

    let (updated, rep) =
        format_para_with_clear_tabs_tracked(&doc_xml, &idx, &scope, &spec, clear_tabs, track)
            .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let has_track_changes = track.is_some() && rep.items_updated > 0;
    let save_rep = commit_package(&mut pkg, input, dest, has_track_changes, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Formatted {} paragraph(s) -> {}",
            rep.items_updated,
            sr.destination.display()
        );
    } else {
        println!("[DRY-RUN] Would format {} paragraph(s).", rep.items_updated);
    }
    Ok(())
}

pub fn parse_twips_or_length(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    if let Ok(twips) = trimmed.parse::<u32>() {
        return Ok(twips);
    }
    parse_length_twips(trimmed).map_err(|e| e.to_string())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn apply_format_page_pkg(
    pkg: &mut DocxPackage,
    section: Option<usize>,
    spec: &PageLayoutSpec,
) -> Result<FormatReport, String> {
    apply_format_page_pkg_with_track(pkg, section, spec, None)
}

#[allow(clippy::too_many_arguments)]
pub fn apply_format_page_pkg_with_track(
    pkg: &mut DocxPackage,
    section: Option<usize>,
    spec: &PageLayoutSpec,
    track: Option<&FormatTrackOptions>,
) -> Result<FormatReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated_doc, rep) = update_section_layout_with_track(&doc_xml, section, spec, track)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_doc);

    if let Some(ref ln_style) = spec.line_number_style
        && !ln_style.is_empty()
    {
        let styles_existed = pkg.has_part("word/styles.xml");
        let base_styles = if styles_existed {
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?
        } else {
            default_minimal_styles_xml().to_string()
        };
        let updated_styles =
            sync_line_number_character_style(&base_styles, ln_style).map_err(|e| e.to_string())?;
        pkg.set_part_string("word/styles.xml", &updated_styles);

        if !styles_existed {
            ensure_styles_part_registered(pkg)?;
        }
    }

    Ok(rep)
}

/// Applies document-level `word/settings.xml` layout flags (`<w:mirrorMargins/>` and
/// `<w:evenAndOddHeaders/>`), creating and registering `word/settings.xml` when enabling
/// a flag on a package that lacks it.
pub fn apply_settings_page_flags(
    pkg: &mut DocxPackage,
    mirror_margins: Option<bool>,
    even_odd: Option<bool>,
) -> Result<bool, String> {
    if mirror_margins.is_none() && even_odd.is_none() {
        return Ok(false);
    }
    let settings_existed = pkg.has_part("word/settings.xml");
    let mut settings_opt = if settings_existed {
        Some(
            pkg.read_part_string("word/settings.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let mut changed = false;

    if let Some(mm) = mirror_margins
        && let Some(updated) =
            set_mirror_margins(settings_opt.as_deref(), mm).map_err(|e| e.to_string())?
    {
        settings_opt = Some(updated);
        changed = true;
    }
    if let Some(eo) = even_odd
        && let Some(updated) =
            set_even_and_odd_headers(settings_opt.as_deref(), eo).map_err(|e| e.to_string())?
    {
        settings_opt = Some(updated);
        changed = true;
    }

    if changed && let Some(ref updated) = settings_opt {
        pkg.set_part_string("word/settings.xml", updated);
        if !settings_existed {
            ensure_settings_part_registered(pkg)?;
        }
    }
    Ok(changed)
}

/// Applies section-level [`PageLayoutSpec`] updates (with optional `<w:sectPrChange>`
/// tracking) and optional `word/settings.xml` toggles (`mirror_margins`, `even_odd`).
pub fn apply_format_page_pkg_with_settings_and_track(
    pkg: &mut DocxPackage,
    section: Option<usize>,
    spec: &PageLayoutSpec,
    mirror_margins: Option<bool>,
    even_odd: Option<bool>,
    track: Option<&FormatTrackOptions>,
) -> Result<FormatReport, String> {
    let has_ln_style = spec
        .line_number_style
        .as_ref()
        .is_some_and(|s| !s.is_empty());
    let mut rep = if !spec.is_sect_empty()
        || has_ln_style
        || (mirror_margins.is_none() && even_odd.is_none())
    {
        apply_format_page_pkg_with_track(pkg, section, spec, track)?
    } else {
        if let Some(sec_idx) = section {
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let sections = list_sections(&doc_xml).map_err(|e| e.to_string())?;
            if sec_idx >= sections.len() {
                return Err(format!(
                    "section index {sec_idx} out of range (0..{})",
                    sections.len()
                ));
            }
        }
        FormatReport {
            action: "format_page".to_string(),
            items_updated: 0,
        }
    };

    let settings_changed = apply_settings_page_flags(pkg, mirror_margins, even_odd)?;
    if settings_changed && rep.items_updated == 0 {
        rep.items_updated = 1;
    }
    Ok(rep)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
/// Executes `wordx format page` on `input`, applying section geometry/margins/gutter
/// and optional `word/settings.xml` toggles (`--mirror-margins`, `--even-odd`).
pub fn cmd_format_page(
    input: &Path,
    output: Option<&Path>,
    paper: Option<&str>,
    orientation: Option<&str>,
    margin: Option<&str>,
    margin_top: Option<&str>,
    margin_bottom: Option<&str>,
    margin_left: Option<&str>,
    margin_right: Option<&str>,
    gutter: Option<&str>,
    line_numbers: Option<&str>,
    line_number_font: Option<&str>,
    line_number_size: Option<&str>,
    line_number_color: Option<&str>,
    doc_grid: Option<&str>,
    lines_per_page: Option<u32>,
    chars_per_line: Option<u32>,
    columns: Option<u32>,
    col_space: Option<&str>,
    col_sep: Option<bool>,
    mirror_margins: Option<bool>,
    even_odd: Option<bool>,
    section: Option<usize>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_format_page_with_track(
        input,
        output,
        paper,
        orientation,
        margin,
        margin_top,
        margin_bottom,
        margin_left,
        margin_right,
        gutter,
        line_numbers,
        line_number_font,
        line_number_size,
        line_number_color,
        doc_grid,
        lines_per_page,
        chars_per_line,
        columns,
        col_space,
        col_sep,
        mirror_margins,
        even_odd,
        section,
        None,
        commit,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_page_with_track(
    input: &Path,
    output: Option<&Path>,
    paper: Option<&str>,
    orientation: Option<&str>,
    margin: Option<&str>,
    margin_top: Option<&str>,
    margin_bottom: Option<&str>,
    margin_left: Option<&str>,
    margin_right: Option<&str>,
    gutter: Option<&str>,
    line_numbers: Option<&str>,
    line_number_font: Option<&str>,
    line_number_size: Option<&str>,
    line_number_color: Option<&str>,
    doc_grid: Option<&str>,
    lines_per_page: Option<u32>,
    chars_per_line: Option<u32>,
    columns: Option<u32>,
    col_space: Option<&str>,
    col_sep: Option<bool>,
    mirror_margins: Option<bool>,
    even_odd: Option<bool>,
    section: Option<usize>,
    track: Option<&FormatTrackOptions>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;

    let all_m = margin
        .map(parse_length_twips)
        .transpose()
        .map_err(|e| e.to_string())?;
    let ln_spec = LineNumberStyleSpec {
        font: line_number_font
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        east_asia: None,
        size_pt: line_number_size
            .map(parse_font_size_pt)
            .transpose()
            .map_err(|e| e.to_string())?,
        color: line_number_color
            .map(normalize_color)
            .transpose()
            .map_err(|e| e.to_string())?,
    };
    let line_number_style = (!ln_spec.is_empty()).then_some(ln_spec);

    let spec = PageLayoutSpec {
        paper: paper
            .map(PaperKind::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        orientation: orientation
            .map(OrientationKind::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        margin_top: margin_top
            .map(parse_length_twips)
            .transpose()
            .map_err(|e| e.to_string())?
            .or(all_m),
        margin_bottom: margin_bottom
            .map(parse_length_twips)
            .transpose()
            .map_err(|e| e.to_string())?
            .or(all_m),
        margin_left: margin_left
            .map(parse_length_twips)
            .transpose()
            .map_err(|e| e.to_string())?
            .or(all_m),
        margin_right: margin_right
            .map(parse_length_twips)
            .transpose()
            .map_err(|e| e.to_string())?
            .or(all_m),
        margin_gutter: gutter.map(parse_twips_or_length).transpose()?,
        line_numbers: line_numbers
            .map(LineNumberMode::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        line_number_style,
        doc_grid: doc_grid
            .map(DocGridKind::parse)
            .transpose()
            .map_err(|e| e.to_string())?,
        lines_per_page,
        chars_per_line,
        columns,
        col_space_twips: col_space.map(parse_twips_or_length).transpose()?,
        col_sep,
    };

    let dry_run = commit.dry_run;
    let rep = apply_format_page_pkg_with_settings_and_track(
        &mut pkg,
        section,
        &spec,
        mirror_margins,
        even_odd,
        track,
    )?;
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let cur_mirror = parse_mirror_margins(settings_xml.as_deref());
    let cur_even_odd = parse_even_and_odd_headers(settings_xml.as_deref());
    let has_track_changes = track.is_some() && !spec.is_sect_empty() && rep.items_updated > 0;
    let save_rep = commit_package(&mut pkg, input, dest, has_track_changes, commit)?;

    #[derive(Serialize)]
    struct PageCliReport {
        #[serde(flatten)]
        report: FormatReport,
        #[serde(skip_serializing_if = "Option::is_none")]
        mirror_margins: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        even_and_odd_headers: Option<bool>,
    }

    if json_out {
        let out = PageCliReport {
            report: rep,
            mirror_margins: mirror_margins.map(|_| cur_mirror),
            even_and_odd_headers: even_odd.map(|_| cur_even_odd),
        };
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Updated {} section(s) page layout (mirrorMargins={}, evenAndOddHeaders={}) -> {}",
            rep.items_updated,
            cur_mirror,
            cur_even_odd,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would update {} section(s) page layout (mirrorMargins={}, evenAndOddHeaders={}).",
            rep.items_updated, cur_mirror, cur_even_odd
        );
    }
    Ok(())
}

pub fn cmd_format_preset_with_track(
    input: &Path,
    output: Option<&Path>,
    preset_name: &str,
    track: Option<&FormatTrackOptions>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let preset = FormatPreset::parse(preset_name).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;

    let dry_run = commit.dry_run;
    let (updated, rep) =
        format_preset_with_track(&doc_xml, preset, track).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let has_track_changes = track.is_some() && rep.items_updated > 0;
    let save_rep = commit_package(&mut pkg, input, dest, has_track_changes, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Applied preset '{preset_name}' ({} updates) -> {}",
            rep.items_updated,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would apply preset '{preset_name}' ({} updates).",
            rep.items_updated
        );
    }
    Ok(())
}

pub fn cmd_format_sections(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let sections = list_sections_with_settings(&doc_xml, settings_xml.as_deref())
        .map_err(|e| e.to_string())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&sections).map_err(|e| e.to_string())?
        );
    } else {
        let mirror_margins = parse_mirror_margins(settings_xml.as_deref());
        let even_and_odd_headers = parse_even_and_odd_headers(settings_xml.as_deref());
        println!(
            "Found {} section(s) (mirrorMargins={}, evenAndOddHeaders={}):",
            sections.len(),
            mirror_margins,
            even_and_odd_headers
        );
        for s in sections {
            println!(
                "  [section {} | {} | para={:?}] orient={} size={:?}x{:?} margins(T/B/L/R/gutter)={:?}/{:?}/{:?}/{:?}/{:?} titlePg={} numFmt={:?} start={:?}",
                s.index,
                if s.is_body_trailing { "body" } else { "inline" },
                s.para_idx,
                s.orientation,
                s.width_twips,
                s.height_twips,
                s.margins.top,
                s.margins.bottom,
                s.margins.left,
                s.margins.right,
                s.margins.gutter,
                s.title_pg,
                s.page_num_format,
                s.page_num_start
            );
        }
    }
    Ok(())
}

fn parse_flex_selector(raw: &str) -> Result<ParaSelector, String> {
    let t = raw.trim();
    let is_para = t.starts_with("id:")
        || t.starts_with("bm:")
        || (t.starts_with('p') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()))
        || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()));
    if is_para {
        ParaSelector::from_args(Some(t), None).map_err(|e| e.to_string())
    } else {
        ParaSelector::from_args(None, Some(t)).map_err(|e| e.to_string())
    }
}

pub fn apply_format_break(pkg: &mut DocxPackage, after: &str, kind: &str) -> Result<(), String> {
    let sel = parse_flex_selector(after)?;
    let break_kind = SectionBreakKind::parse(kind).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated = insert_section_break(&doc_xml, &sel, break_kind).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(())
}

pub fn apply_format_page_break(pkg: &mut DocxPackage, after: &str) -> Result<(), String> {
    apply_format_break(pkg, after, "page")
}

pub fn cmd_format_break(
    input: &Path,
    output: Option<&Path>,
    after: &str,
    kind: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_format_break(&mut pkg, after, kind)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct BreakReport {
        after: String,
        kind: String,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = BreakReport {
        after: after.to_string(),
        kind: SectionBreakKind::parse(kind)
            .map(|k| k.as_str().to_string())
            .unwrap_or_else(|_| kind.to_string()),
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = rep
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        println!(
            "{prefix} Inserted {} break after '{}'{tail}",
            rep.kind, rep.after
        );
    }
    Ok(())
}

pub fn cmd_format_page_break(
    input: &Path,
    output: Option<&Path>,
    after: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_format_page_break(&mut pkg, after)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct PageBreakReport {
        after: String,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = PageBreakReport {
        after: after.to_string(),
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Inserted page break after '{after}'{}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_format_landscape(
    pkg: &mut DocxPackage,
    range: &str,
) -> Result<(usize, usize), String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (start_p, end_excl) = parse_range(Some(range), idx.paragraphs.len())?;
    if start_p >= end_excl || start_p >= idx.paragraphs.len() {
        return Err(format!("invalid or empty landscape range '{range}'"));
    }
    let end_p = end_excl.saturating_sub(1).max(start_p);
    let updated = wrap_range_as_landscape_section(
        &doc_xml,
        &ParaSelector::Index(start_p),
        &ParaSelector::Index(end_p),
    )
    .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok((start_p, end_p))
}

pub fn cmd_format_landscape(
    input: &Path,
    output: Option<&Path>,
    range: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let (start_p, end_p) = apply_format_landscape(&mut pkg, range)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct LandscapeReport {
        start_para: usize,
        end_para: usize,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = LandscapeReport {
        start_para: start_p,
        end_para: end_p,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Wrapped p{start_p}..p{end_p} in landscape section{}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_format_page_num(
    pkg: &mut DocxPackage,
    section_idx: usize,
    format: Option<&str>,
    restart_at: Option<u32>,
    title_pg: Option<bool>,
) -> Result<(), String> {
    let parsed_fmt = format
        .map(PageNumberFormat::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated = set_section_page_numbers(&doc_xml, section_idx, parsed_fmt, restart_at, title_pg)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(())
}

/// Configures section page numbering, `<w:titlePg/>`, and optional `<w:evenAndOddHeaders/>`
/// in `word/settings.xml`.
pub fn apply_format_page_num_with_opts(
    pkg: &mut DocxPackage,
    section_idx: usize,
    format: Option<&str>,
    restart_at: Option<u32>,
    title_pg: Option<bool>,
    even_odd: Option<bool>,
) -> Result<(), String> {
    if format.is_some() || restart_at.is_some() || title_pg.is_some() || even_odd.is_none() {
        apply_format_page_num(pkg, section_idx, format, restart_at, title_pg)?;
    } else {
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let sections = list_sections(&doc_xml).map_err(|e| e.to_string())?;
        if section_idx >= sections.len() {
            return Err(format!(
                "section index {section_idx} out of range (0..{})",
                sections.len()
            ));
        }
    }
    apply_settings_page_flags(pkg, None, even_odd)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Executes `wordx format page-num`, updating section numbering and optionally toggling
/// `<w:evenAndOddHeaders/>` in `word/settings.xml`.
pub fn cmd_format_page_num(
    input: &Path,
    output: Option<&Path>,
    section_idx: usize,
    format: Option<&str>,
    restart_at: Option<u32>,
    title_pg: Option<bool>,
    even_odd: Option<bool>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_format_page_num_with_opts(
        &mut pkg,
        section_idx,
        format,
        restart_at,
        title_pg,
        even_odd,
    )?;
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let cur_even_odd = parse_even_and_odd_headers(settings_xml.as_deref());
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct PageNumReport {
        section: usize,
        format: Option<String>,
        restart: Option<u32>,
        title_pg: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        even_and_odd_headers: Option<bool>,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = PageNumReport {
        section: section_idx,
        format: format.map(str::to_string),
        restart: restart_at,
        title_pg,
        even_and_odd_headers: even_odd.map(|_| cur_even_odd),
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated section {section_idx} page numbering{}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn cmd_format_styles(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let styles: Vec<StyleDef> = if pkg.has_part("word/styles.xml") {
        let styles_xml = pkg
            .read_part_string("word/styles.xml")
            .map_err(|e| e.to_string())?;
        list_styles(&styles_xml).map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&styles).map_err(|e| e.to_string())?
        );
    } else if styles.is_empty() {
        println!("No styles found (word/styles.xml missing or empty).");
    } else {
        println!("Found {} style(s):", styles.len());
        for s in styles {
            println!(
                "  [{}] type={} name={:?} basedOn={:?} default={}",
                escape_terminal_text(&s.style_id),
                escape_terminal_text(&s.style_type),
                s.name.as_deref().map(escape_terminal_text),
                s.based_on.as_deref().map(escape_terminal_text),
                s.is_default
            );
        }
    }
    Ok(())
}

pub fn apply_format_fonts(pkg: &DocxPackage) -> Result<FontTableAuditReport, String> {
    apply_format_fonts_with_predecoded(pkg, None)
}

pub fn apply_format_fonts_with_predecoded(
    pkg: &DocxPackage,
    predecoded_doc_xml: Option<&str>,
) -> Result<FontTableAuditReport, String> {
    let owned_doc_xml: String;
    let doc_xml = match predecoded_doc_xml {
        Some(xml) => xml,
        None => {
            owned_doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            owned_doc_xml.as_str()
        }
    };
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let ft_xml = if pkg.has_part("word/fontTable.xml") {
        Some(
            pkg.read_part_string("word/fontTable.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let ft_rels_xml = if pkg.has_part("word/_rels/fontTable.xml.rels") {
        Some(
            pkg.read_part_string("word/_rels/fontTable.xml.rels")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let parts = pkg.part_names();
    audit_font_table(
        ft_xml.as_deref(),
        ft_rels_xml.as_deref(),
        doc_xml,
        styles_xml.as_deref(),
        &parts,
    )
    .map_err(|e| e.to_string())
}

fn is_font_reference_xml_part(part: &str) -> bool {
    matches!(
        part,
        "word/document.xml"
            | "word/styles.xml"
            | "word/numbering.xml"
            | "word/footnotes.xml"
            | "word/endnotes.xml"
            | "word/comments.xml"
    ) || ((part.starts_with("word/header")
        || part.starts_with("word/footer")
        || part.starts_with("word/theme/"))
        && part.ends_with(".xml"))
}

pub fn apply_clean_unused_fonts(
    pkg: &mut DocxPackage,
    dry_run: bool,
) -> Result<CleanUnusedFontsReport, String> {
    if !pkg.has_part("word/fontTable.xml") {
        return Ok(CleanUnusedFontsReport {
            removed_fonts: Vec::new(),
            kept_fonts: 0,
            removed_rels: 0,
        });
    }
    let ft_xml = pkg
        .read_part_string("word/fontTable.xml")
        .map_err(|e| e.to_string())?;
    let ft_rels_xml = if pkg.has_part("word/_rels/fontTable.xml.rels") {
        Some(
            pkg.read_part_string("word/_rels/fontTable.xml.rels")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let mut ref_part_names: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|p| is_font_reference_xml_part(p))
        .collect();
    ref_part_names.sort();
    let mut ref_xmls = Vec::with_capacity(ref_part_names.len());
    for part in &ref_part_names {
        ref_xmls.push(pkg.read_part_string(part).map_err(|e| e.to_string())?);
    }
    let ref_slices: Vec<&str> = ref_xmls.iter().map(String::as_str).collect();

    let (updated_ft, updated_rels, rep) =
        clean_unused_fonts_in_font_table(&ft_xml, ft_rels_xml.as_deref(), &ref_slices)
            .map_err(|e| e.to_string())?;

    if !dry_run && (!rep.removed_fonts.is_empty() || rep.removed_rels > 0) {
        if updated_ft != ft_xml {
            pkg.set_part_string("word/fontTable.xml", &updated_ft);
        }
        if let Some(new_rels) = updated_rels
            && ft_rels_xml.as_deref() != Some(new_rels.as_str())
        {
            pkg.set_part_string("word/_rels/fontTable.xml.rels", &new_rels);
        }
    }

    Ok(rep)
}

pub fn cmd_format_fonts_clean(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut staged_pkg = (dry_run && commit.diff).then(|| pkg.clone());
    let rep = apply_clean_unused_fonts(&mut pkg, dry_run)?;
    let changed = !rep.removed_fonts.is_empty() || rep.removed_rels > 0;
    let save_rep = if changed || output.is_some() || has_if_match {
        if let Some(ref mut sp) = staged_pkg {
            let _ = apply_clean_unused_fonts(sp, false)?;
            commit_package(sp, input, dest, false, commit)?
        } else {
            commit_package(&mut pkg, input, dest, false, commit)?
        }
    } else {
        None
    };

    #[derive(Serialize)]
    struct CleanUnusedFontsCliReport {
        #[serde(flatten)]
        report: CleanUnusedFontsReport,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = CleanUnusedFontsCliReport {
        report: rep,
        dry_run,
        destination: save_rep.map(|sr| sr.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Cleaned unused fonts (removed={}, kept={}, removed_rels={}){}",
            out.report.removed_fonts.len(),
            out.report.kept_fonts,
            out.report.removed_rels,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn cmd_format_fonts(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_format_fonts(&pkg)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "fontTable.xml: {} | declared={} | used={} | embedded={} | unembedded_non_standard={} | broken_embeds={}",
            if rep.has_font_table {
                "present"
            } else {
                "absent"
            },
            rep.declared_fonts.len(),
            rep.used_fonts.len(),
            rep.embedded_fonts.len(),
            rep.unembedded_non_standard_fonts.len(),
            rep.broken_embeds.len()
        );
        for f in &rep.declared_fonts {
            println!(
                "  - {} (embedded={}, doc={}, styles={}, embeds={})",
                escape_terminal_text(&f.name),
                f.is_embedded,
                f.used_in_document,
                f.used_in_styles,
                f.embeds.len()
            );
        }
        if !rep.unembedded_non_standard_fonts.is_empty() {
            println!(
                "Unembedded non-standard fonts: {}",
                escape_terminal_text(&rep.unembedded_non_standard_fonts.join(", "))
            );
        }
        if !rep.broken_embeds.is_empty() {
            println!(
                "Broken embeds: {}",
                escape_terminal_text(&rep.broken_embeds.join("; "))
            );
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct StyleSetReport {
    pub requested_style: String,
    pub resolved_style_id: String,
    pub style_updated: bool,
    pub paragraphs_updated: usize,
    #[serde(default)]
    pub numbering_levels_synced: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_format_style_set(
    pkg: &mut DocxPackage,
    requested_style: &str,
    range: Option<&str>,
    font: Option<&str>,
    east_asia: Option<&str>,
    size_str: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    color: Option<&str>,
    align: Option<&str>,
) -> Result<StyleSetReport, String> {
    apply_format_style_set_with_opts(
        pkg,
        requested_style,
        range,
        font,
        east_asia,
        size_str,
        bold,
        italic,
        color,
        align,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_format_style_set_with_opts(
    pkg: &mut DocxPackage,
    requested_style: &str,
    range: Option<&str>,
    font: Option<&str>,
    east_asia: Option<&str>,
    size_str: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    color: Option<&str>,
    align: Option<&str>,
    sync_numbering: bool,
) -> Result<StyleSetReport, String> {
    let size_pt = size_str
        .map(parse_font_size_pt)
        .transpose()
        .map_err(|e| e.to_string())?;
    let normalized_color = color
        .map(normalize_color)
        .transpose()
        .map_err(|e| e.to_string())?;

    let has_style_props = font.is_some()
        || east_asia.is_some()
        || size_pt.is_some()
        || bold.is_some()
        || italic.is_some()
        || normalized_color.is_some()
        || align.is_some();

    let resolved_id = if pkg.has_part("word/styles.xml") {
        let styles_xml = pkg
            .read_part_string("word/styles.xml")
            .map_err(|e| e.to_string())?;
        let rid = resolve_style_id(&styles_xml, requested_style)
            .unwrap_or_else(|| requested_style.trim().to_string());
        if has_style_props {
            let spec = StyleSpec {
                style_id: rid.clone(),
                style_type: "paragraph".to_string(),
                name: None,
                based_on: None,
                font: font.map(str::to_string),
                east_asia_font: east_asia.map(str::to_string),
                size_pt,
                bold,
                italic,
                color: normalized_color.clone(),
                align: align
                    .map(AlignKind::parse)
                    .transpose()
                    .map_err(|e| e.to_string())?,
                ..Default::default()
            };
            let updated_styles =
                create_or_update_style(&styles_xml, &spec).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/styles.xml", &updated_styles);
        }
        rid
    } else {
        if has_style_props {
            return Err(
                "word/styles.xml not found in package; cannot define style properties".to_string(),
            );
        }
        requested_style.trim().to_string()
    };

    let paragraphs_updated = if let Some(r) = range {
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
        let (s, e) = parse_range(Some(r), idx.paragraphs.len())?;
        let updated_doc =
            apply_paragraph_style(&doc_xml, s, e, &resolved_id).map_err(|e| e.to_string())?;
        pkg.set_part_string("word/document.xml", &updated_doc);
        e.saturating_sub(s)
    } else {
        0
    };

    let has_text_props = font.is_some()
        || east_asia.is_some()
        || size_pt.is_some()
        || bold.is_some()
        || italic.is_some()
        || normalized_color.is_some();
    let mut numbering_levels_synced = 0usize;
    if sync_numbering && has_text_props && pkg.has_part("word/numbering.xml") {
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let numbering_xml = pkg
            .read_part_string("word/numbering.xml")
            .map_err(|e| e.to_string())?;
        let styles_xml = if pkg.has_part("word/styles.xml") {
            Some(
                pkg.read_part_string("word/styles.xml")
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
        let target_paras =
            resolve_scope(&idx, &ParaScope::Style(resolved_id.clone())).unwrap_or_default();
        let text_spec = TextFormatSpec {
            font: font.map(str::to_string),
            east_asia: east_asia.map(str::to_string),
            size_pt,
            color: normalized_color,
            bold,
            italic,
            ..Default::default()
        };
        let (updated_nxml, sync_rep) = sync_heading_numbering_fonts(
            &doc_xml,
            &numbering_xml,
            styles_xml.as_deref(),
            &target_paras,
            Some(&resolved_id),
            &text_spec,
        )
        .map_err(|e| e.to_string())?;
        if sync_rep.levels_updated > 0 {
            pkg.set_part_string("word/numbering.xml", &updated_nxml);
            numbering_levels_synced = sync_rep.levels_updated;
        }
    }

    Ok(StyleSetReport {
        requested_style: requested_style.to_string(),
        resolved_style_id: resolved_id,
        style_updated: has_style_props,
        paragraphs_updated,
        numbering_levels_synced,
        dry_run: false,
        destination: None,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_style_set_with_opts(
    input: &Path,
    output: Option<&Path>,
    style_id: &str,
    range: Option<&str>,
    font: Option<&str>,
    east_asia: Option<&str>,
    size_str: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    color: Option<&str>,
    align: Option<&str>,
    sync_numbering: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_format_style_set_with_opts(
        &mut pkg,
        style_id,
        range,
        font,
        east_asia,
        size_str,
        bold,
        italic,
        color,
        align,
        sync_numbering,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let sync_note = if rep.numbering_levels_synced > 0 {
            format!(", numbering_synced={}", rep.numbering_levels_synced)
        } else {
            String::new()
        };
        println!(
            "{prefix} Style '{}' -> '{}' (style_updated={}, paragraphs_updated={}{sync_note}){}",
            escape_terminal_text(&rep.requested_style),
            escape_terminal_text(&rep.resolved_style_id),
            rep.style_updated,
            rep.paragraphs_updated,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_clear_with_scope(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = pkg.read_part_string("word/styles.xml").ok();
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let scope = resolve_format_scope(
        &doc_xml,
        styles_xml.as_deref(),
        &idx,
        all,
        include_tables,
        range,
        anchor,
        scope_query,
    )?;
    let indices = resolve_scope(&idx, &scope).map_err(|e| e.to_string())?;
    let count = indices.len();
    let updated =
        clear_direct_formatting_for_indices(&doc_xml, &idx, &indices).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct ClearReport {
        range: String,
        paragraphs_cleared: usize,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = ClearReport {
        range: range
            .map(str::to_string)
            .unwrap_or_else(|| format!("{count} paragraph(s)")),
        paragraphs_cleared: count,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Cleared direct formatting across {count} paragraph(s){}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn ensure_styles_part_registered(pkg: &mut DocxPackage) -> Result<(), String> {
    if pkg.has_part("[Content_Types].xml") {
        let ct = pkg
            .read_part_string("[Content_Types].xml")
            .map_err(|e| e.to_string())?;
        let (updated_ct, ct_changed) =
            ensure_styles_in_content_types(&ct).map_err(|e| e.to_string())?;
        if ct_changed {
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        }
    }
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?;
        let (updated_rels, rels_changed) =
            ensure_styles_in_rels(&rels).map_err(|e| e.to_string())?;
        if rels_changed {
            pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct FormatTocOptions {
    pub levels: Option<String>,
    pub label: Option<String>,
    pub populate: bool,
    pub wrap_sdt: bool,
    pub harden_styles: bool,
    pub update_fields_on_open: bool,
}

impl Default for FormatTocOptions {
    fn default() -> Self {
        Self {
            levels: None,
            label: None,
            populate: true,
            wrap_sdt: false,
            harden_styles: false,
            update_fields_on_open: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FormatTocReport {
    pub kind: TocKind,
    pub populated: bool,
    pub wrap_sdt: bool,
    #[serde(default)]
    pub refreshed_existing: bool,
    #[serde(default)]
    pub toc_fields_updated: usize,
    #[serde(default)]
    pub sdt_toc_fields_updated: usize,
    #[serde(default)]
    pub entries_populated: usize,
    pub styles_hardened: bool,
    pub update_fields_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toc_styles: Option<HardenTocStylesReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

pub fn apply_format_toc(
    pkg: &mut DocxPackage,
    kind_raw: &str,
    after: Option<&str>,
    title: Option<&str>,
) -> Result<TocKind, String> {
    apply_format_toc_with_opts(pkg, kind_raw, after, title, &FormatTocOptions::default())
        .map(|r| r.kind)
}

pub fn apply_format_toc_with_opts(
    pkg: &mut DocxPackage,
    kind_raw: &str,
    after: Option<&str>,
    title: Option<&str>,
    opts: &FormatTocOptions,
) -> Result<FormatTocReport, String> {
    let kind = TocKind::parse(kind_raw).map_err(|e| e.to_string())?;
    let sel = after
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_flex_selector)
        .transpose()?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let toc_opts = TocInsertOptions {
        levels: opts.levels.clone(),
        label: opts.label.clone(),
        populate: opts.populate,
        wrap_sdt: opts.wrap_sdt,
    };
    let (updated, toc_rep) = insert_or_refresh_toc_field_with_opts(
        &doc_xml,
        sel.as_ref(),
        kind,
        title,
        &toc_opts,
        styles_xml.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }

    let toc_styles = if opts.harden_styles {
        Some(apply_format_toc_styles(
            pkg,
            None,
            None,
            opts.levels.as_deref(),
            false,
        )?)
    } else {
        None
    };

    if opts.update_fields_on_open {
        enable_update_fields_in_settings(pkg)?;
    }

    Ok(FormatTocReport {
        kind: toc_rep.kind,
        populated: toc_rep.populated,
        wrap_sdt: toc_rep.wrap_sdt,
        refreshed_existing: toc_rep.refreshed_existing,
        toc_fields_updated: toc_rep.toc_fields_updated,
        sdt_toc_fields_updated: toc_rep.sdt_toc_fields_updated,
        entries_populated: toc_rep.entries_populated,
        styles_hardened: opts.harden_styles,
        update_fields_enabled: opts.update_fields_on_open,
        toc_styles,
        warnings: toc_rep.warnings,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_toc_with_opts(
    input: &Path,
    output: Option<&Path>,
    kind_raw: &str,
    after: Option<&str>,
    title: Option<&str>,
    opts: &FormatTocOptions,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let toc_rep = apply_format_toc_with_opts(&mut pkg, kind_raw, after, title, opts)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct TocCliReport {
        #[serde(flatten)]
        report: FormatTocReport,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = TocCliReport {
        report: toc_rep,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let open_mode = if rep.report.update_fields_enabled {
            "updateFields=true"
        } else {
            "quiet-open"
        };
        let verb = if rep.report.refreshed_existing {
            "Refreshed existing"
        } else {
            "Inserted"
        };
        println!(
            "{prefix} {verb} {:?} field (populated={}, wrap_sdt={}, refreshed_existing={}, styles_hardened={}, {open_mode}){}",
            rep.report.kind,
            rep.report.populated,
            rep.report.wrap_sdt,
            rep.report.refreshed_existing,
            rep.report.styles_hardened,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
        for w in &rep.report.warnings {
            println!("  [WARNING] {}", escape_terminal_text(w));
        }
    }
    Ok(())
}

pub fn apply_format_toc_styles(
    pkg: &mut DocxPackage,
    latin_font: Option<&str>,
    cjk_font: Option<&str>,
    levels: Option<&str>,
    dry_run: bool,
) -> Result<HardenTocStylesReport, String> {
    let parsed_levels = levels
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_toc_level_range)
        .transpose()
        .map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_existed = pkg.has_part("word/styles.xml");
    let base_styles = if styles_existed {
        pkg.read_part_string("word/styles.xml")
            .map_err(|e| e.to_string())?
    } else {
        default_minimal_styles_xml().to_string()
    };
    let opts = HardenTocStylesOptions {
        font: latin_font.map(str::to_string),
        east_asia_font: cjk_font.map(str::to_string),
        include_table_of_figures: true,
        levels: parsed_levels,
        dry_run,
    };
    let (updated_styles, rep) =
        harden_toc_styles(&doc_xml, &base_styles, &opts).map_err(|e| e.to_string())?;
    let styles_updated = rep.updated_styles.len() + rep.created_styles.len();
    if !dry_run && styles_updated > 0 && updated_styles != base_styles {
        pkg.set_part_string("word/styles.xml", &updated_styles);
        if !styles_existed {
            ensure_styles_part_registered(pkg)?;
        }
    }
    Ok(rep)
}

#[derive(Debug, Clone, Default)]
pub struct FormatBibStyleOptions {
    pub latin_font: Option<String>,
    pub cjk_font: Option<String>,
    pub hanging_indent: Option<String>,
    pub space_before_twips: Option<u32>,
    pub space_after_twips: Option<u32>,
    pub line_spacing: Option<String>,
    pub size: Option<String>,
    pub keep_next_bilingual: bool,
    pub create_if_missing: Option<bool>,
    pub create_zotero_bibliography: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FormatBibStyleFullReport {
    #[serde(flatten)]
    pub styles: HardenBibliographyStyleReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paragraphs: Option<BibParaHardeningReport>,
}

impl FormatBibStyleFullReport {
    pub fn total_changes(&self) -> usize {
        self.styles.styles_updated
            + self.styles.styles_created
            + self.paragraphs.as_ref().map_or(0, |p| {
                p.keep_next_added
                    + p.runs_resized
                    + p.paras_resized
                    + p.first_line_cleared
                    + p.ppr_rpr_normalized
            })
    }
}

pub fn parse_bib_size_half_pt(raw: &str) -> Result<u32, String> {
    let pt = parse_font_size_pt(raw).map_err(|e| e.to_string())?;
    Ok((pt * 2.0).round().max(1.0) as u32)
}

pub fn apply_format_bib_style_full(
    pkg: &mut DocxPackage,
    opts: &FormatBibStyleOptions,
) -> Result<FormatBibStyleFullReport, String> {
    let font_size_half_pt = opts
        .size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_bib_size_half_pt)
        .transpose()?;

    let mut harden_opts = HardenBibliographyStyleOptions {
        font: opts.latin_font.clone(),
        east_asia_font: opts.cjk_font.clone(),
        space_before_twips: opts.space_before_twips,
        space_after_twips: opts.space_after_twips,
        font_size_half_pt,
        create_zotero_bibliography: opts.create_zotero_bibliography,
        dry_run: opts.dry_run,
        ..Default::default()
    };
    if let Some(ref hi) = opts.hanging_indent {
        harden_opts.hanging_twips = parse_twips_or_length(hi)?;
    }
    if let Some(ref ls) = opts.line_spacing {
        harden_opts.line_spacing = Some(LineSpacingSpec::parse(ls).map_err(|e| e.to_string())?);
    }
    if let Some(create) = opts.create_if_missing {
        harden_opts.create_if_missing = create;
    }

    let styles_existed = pkg.has_part("word/styles.xml");
    let base_styles = if styles_existed {
        pkg.read_part_string("word/styles.xml")
            .map_err(|e| e.to_string())?
    } else {
        default_minimal_styles_xml().to_string()
    };
    let (updated_styles, rep) =
        harden_bibliography_styles(&base_styles, &harden_opts).map_err(|e| e.to_string())?;
    let styles_changed = rep.styles_updated + rep.styles_created;
    if !opts.dry_run && styles_changed > 0 && updated_styles != base_styles {
        pkg.set_part_string("word/styles.xml", &updated_styles);
        if !styles_existed {
            ensure_styles_part_registered(pkg)?;
        }
    }

    let paragraphs = if pkg.has_part("word/document.xml") {
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let para_opts = BibParaHardeningOptions {
            font_size_half_pt,
            keep_next_bilingual: opts.keep_next_bilingual,
            clear_first_line_indent: true,
            hanging_twips: Some(harden_opts.hanging_twips),
            latin_font: Some(rep.latin_font.clone()),
            east_asia_font: Some(rep.east_asia_font.clone()),
            normalize_ppr_rpr: true,
            dry_run: opts.dry_run,
        };
        let (updated_doc, para_rep) =
            harden_bibliography_paragraphs_with_opts(&doc_xml, &para_opts)
                .map_err(|e| e.to_string())?;
        let para_changed = para_rep.keep_next_added
            + para_rep.runs_resized
            + para_rep.paras_resized
            + para_rep.first_line_cleared
            + para_rep.ppr_rpr_normalized;
        if !opts.dry_run && para_changed > 0 && updated_doc != doc_xml {
            pkg.set_part_string("word/document.xml", &updated_doc);
        }
        Some(para_rep)
    } else {
        None
    };

    Ok(FormatBibStyleFullReport {
        styles: rep,
        paragraphs,
    })
}

pub fn apply_format_bib_style(
    pkg: &mut DocxPackage,
    opts: &FormatBibStyleOptions,
) -> Result<HardenBibliographyStyleReport, String> {
    apply_format_bib_style_full(pkg, opts).map(|f| f.styles)
}

pub fn cmd_format_bib_style(
    input: &Path,
    output: Option<&Path>,
    opts: &FormatBibStyleOptions,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut staged_pkg = (dry_run && commit.diff).then(|| pkg.clone());
    let full = apply_format_bib_style_full(&mut pkg, opts)?;
    let total_changed = full.total_changes();
    let save_rep = if total_changed > 0 || output.is_some() || has_if_match {
        if let Some(ref mut sp) = staged_pkg {
            let staged_opts = FormatBibStyleOptions {
                dry_run: false,
                ..opts.clone()
            };
            let _ = apply_format_bib_style_full(sp, &staged_opts)?;
            commit_package(sp, input, dest, false, commit)?
        } else {
            commit_package(&mut pkg, input, dest, false, commit)?
        }
    } else {
        None
    };

    #[derive(Serialize)]
    struct BibStyleCliReport {
        #[serde(flatten)]
        report: FormatBibStyleFullReport,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = BibStyleCliReport {
        report: full,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.report.styles.dry_run {
            "[DRY-RUN]"
        } else {
            "[OK]"
        };
        let para_note = out
            .report
            .paragraphs
            .as_ref()
            .map(|p| {
                let mut extras = String::new();
                if p.first_line_cleared > 0 {
                    extras.push_str(&format!(", first_line_cleared={}", p.first_line_cleared));
                }
                if p.ppr_rpr_normalized > 0 {
                    extras.push_str(&format!(", ppr_rpr_normalized={}", p.ppr_rpr_normalized));
                }
                format!(
                    ", bib_paras={}, keep_next_added={}, runs_resized={}, paras_resized={}{extras}",
                    p.bib_paragraphs_scanned, p.keep_next_added, p.runs_resized, p.paras_resized
                )
            })
            .unwrap_or_default();
        println!(
            "{prefix} Hardened bibliography styles (updated={}, created={}, unchanged={}, hanging={}tw, fonts={}/{}{para_note}){}",
            out.report.styles.styles_updated,
            out.report.styles.styles_created,
            out.report.styles.unchanged_styles.len(),
            out.report.styles.hanging_twips,
            escape_terminal_text(&out.report.styles.latin_font),
            escape_terminal_text(&out.report.styles.east_asia_font),
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_toc_styles(
    input: &Path,
    output: Option<&Path>,
    latin_font: Option<&str>,
    cjk_font: Option<&str>,
    levels: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut staged_pkg = (dry_run && commit.diff).then(|| pkg.clone());
    let rep = apply_format_toc_styles(&mut pkg, latin_font, cjk_font, levels, dry_run)?;
    let styles_updated = rep.updated_styles.len() + rep.created_styles.len();
    let save_rep = if styles_updated > 0 || output.is_some() || has_if_match {
        if let Some(ref mut sp) = staged_pkg {
            let _ = apply_format_toc_styles(sp, latin_font, cjk_font, levels, false)?;
            commit_package(sp, input, dest, false, commit)?
        } else {
            commit_package(&mut pkg, input, dest, false, commit)?
        }
    } else {
        None
    };

    #[derive(Serialize)]
    struct TocStylesCliReport {
        #[serde(flatten)]
        report: HardenTocStylesReport,
        styles_updated: usize,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = TocStylesCliReport {
        report: rep,
        styles_updated,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.report.dry_run {
            "[DRY-RUN]"
        } else {
            "[OK]"
        };
        println!(
            "{prefix} Hardened TOC styles (updated={}, created={}, tab_pos={}tw, fonts={}/{}){}",
            out.report.updated_styles.len(),
            out.report.created_styles.len(),
            out.report.tab_pos_twips,
            escape_terminal_text(&out.report.latin_font),
            escape_terminal_text(&out.report.east_asia_font),
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_format_clean_outline(
    pkg: &mut DocxPackage,
    dry_run: bool,
) -> Result<CleanOutlineReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let (updated_doc, rep) = clean_stray_outline_levels(&doc_xml, styles_xml.as_deref(), dry_run)
        .map_err(|e| e.to_string())?;
    if !dry_run && rep.cleaned_count > 0 && updated_doc != doc_xml {
        pkg.set_part_string("word/document.xml", &updated_doc);
    }
    Ok(rep)
}

pub fn cmd_format_clean_outline(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut staged_pkg = (dry_run && commit.diff).then(|| pkg.clone());
    let rep = apply_format_clean_outline(&mut pkg, dry_run)?;
    let save_rep = if rep.cleaned_count > 0 || output.is_some() || has_if_match {
        if let Some(ref mut sp) = staged_pkg {
            let _ = apply_format_clean_outline(sp, false)?;
            commit_package(sp, input, dest, false, commit)?
        } else {
            commit_package(&mut pkg, input, dest, false, commit)?
        }
    } else {
        None
    };

    #[derive(Serialize)]
    struct CleanOutlineCliReport {
        #[serde(flatten)]
        report: CleanOutlineReport,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = CleanOutlineCliReport {
        report: rep,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.report.dry_run {
            "[DRY-RUN]"
        } else {
            "[OK]"
        };
        println!(
            "{prefix} Outline cleanup (scanned={}, cleaned={}, preserved_headings={}){}",
            out.report.scanned_with_outline_lvl,
            out.report.cleaned_count,
            out.report.preserved_heading_count,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn collect_hf_parts(pkg: &DocxPackage) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for name in pkg.part_names() {
        if (name.starts_with("word/header")
            || name.starts_with("word/footer")
            || name.starts_with("word/_rels/header")
            || name.starts_with("word/_rels/footer"))
            && let Ok(xml) = pkg.read_part_string(&name)
        {
            map.insert(name, xml);
        }
    }
    map
}

const MINIMAL_DOC_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

pub fn apply_header_footer_list(pkg: &DocxPackage) -> Result<HeaderFooterListReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels").ok();
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let parts = collect_hf_parts(pkg);
    list_headers_footers(
        &doc_xml,
        rels_xml.as_deref(),
        settings_xml.as_deref(),
        &parts,
    )
    .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_header_footer_set(
    pkg: &mut DocxPackage,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind_raw: &str,
    text: Option<&str>,
    align: Option<&str>,
    page_num: bool,
    num_pages: bool,
    style_ref: Option<&str>,
    title_pg: Option<bool>,
) -> Result<SetHeaderFooterResult, String> {
    apply_header_footer_set_with_even_odd(
        pkg,
        section_idx,
        slot,
        kind_raw,
        text,
        align,
        page_num,
        num_pages,
        style_ref,
        title_pg,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
/// Creates or updates a section header/footer and optionally toggles `<w:evenAndOddHeaders/>`
/// in `word/settings.xml`, registering `word/settings.xml` if newly created.
pub fn apply_header_footer_set_with_even_odd(
    pkg: &mut DocxPackage,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind_raw: &str,
    text: Option<&str>,
    align: Option<&str>,
    page_num: bool,
    num_pages: bool,
    style_ref: Option<&str>,
    title_pg: Option<bool>,
    even_and_odd: Option<bool>,
) -> Result<SetHeaderFooterResult, String> {
    let kind = HeaderFooterKind::parse(kind_raw).map_err(|e| e.to_string())?;
    let align_kind = align
        .map(AlignKind::parse)
        .transpose()
        .map_err(|e| e.to_string())?;

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg
        .read_part_string("word/_rels/document.xml.rels")
        .unwrap_or_else(|_| MINIMAL_DOC_RELS.to_string());
    let ct_xml = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let part_names = pkg.part_names();
    let parts = collect_hf_parts(pkg);

    let spec = SetHeaderFooterSpec {
        text: text.map(str::to_string),
        align: align_kind,
        page_num,
        num_pages,
        style_ref: style_ref.map(str::to_string),
        title_pg,
        even_and_odd,
    };

    let res = set_header_footer(
        &doc_xml,
        &rels_xml,
        &ct_xml,
        settings_xml.as_deref(),
        &part_names,
        &parts,
        section_idx,
        slot,
        kind,
        &spec,
    )
    .map_err(|e| e.to_string())?;

    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string(&res.part_path, &res.updated_part_xml);
    if let Some(ref ct) = res.updated_content_types_xml {
        pkg.set_part_string("[Content_Types].xml", ct);
    }
    if let Some(ref rels) = res.updated_rels_xml {
        pkg.set_part_string("word/_rels/document.xml.rels", rels);
    }
    if let Some(ref settings) = res.updated_settings_xml {
        let settings_existed = pkg.has_part("word/settings.xml");
        pkg.set_part_string("word/settings.xml", settings);
        if !settings_existed {
            ensure_settings_part_registered(pkg)?;
        }
    }

    Ok(res)
}

pub fn apply_header_footer_unlink(
    pkg: &mut DocxPackage,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind_raw: &str,
) -> Result<UnlinkHeaderFooterResult, String> {
    let kind = HeaderFooterKind::parse(kind_raw).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg
        .read_part_string("word/_rels/document.xml.rels")
        .unwrap_or_else(|_| MINIMAL_DOC_RELS.to_string());
    let ct_xml = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;
    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
    let part_names = pkg.part_names();
    let parts = collect_hf_parts(pkg);

    let res = unlink_header_footer(
        &doc_xml,
        &rels_xml,
        &ct_xml,
        settings_xml.as_deref(),
        &part_names,
        &parts,
        section_idx,
        slot,
        kind,
    )
    .map_err(|e| e.to_string())?;

    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string(&res.new_part_path, &res.new_part_xml);
    if let Some((ref rels_path, ref rels_content)) = res.cloned_rels_part {
        pkg.set_part_string(rels_path, rels_content);
    }
    if let Some(ref ct) = res.updated_content_types_xml {
        pkg.set_part_string("[Content_Types].xml", ct);
    }
    if let Some(ref rels) = res.updated_rels_xml {
        pkg.set_part_string("word/_rels/document.xml.rels", rels);
    }
    if let Some(ref settings) = res.updated_settings_xml {
        pkg.set_part_string("word/settings.xml", settings);
    }

    Ok(res)
}

pub fn cmd_header_footer_list(
    path: &Path,
    slot: HeaderFooterSlot,
    json_out: bool,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_header_footer_list(&pkg)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    let slot_label = match slot {
        HeaderFooterSlot::Header => "Headers",
        HeaderFooterSlot::Footer => "Footers",
    };
    println!(
        "{slot_label} across {} section(s) (evenAndOddHeaders={}):",
        rep.sections.len(),
        rep.even_and_odd_headers
    );
    for sec in &rep.sections {
        println!(
            "  [section {}] trailing={} titlePg={}",
            sec.section_idx, sec.is_body_trailing, sec.title_pg
        );
        let refs = match slot {
            HeaderFooterSlot::Header => &sec.headers,
            HeaderFooterSlot::Footer => &sec.footers,
        };
        if refs.is_empty() {
            println!("    (none)");
        } else {
            for r in refs {
                println!(
                    "    type={:?} rId={} part={:?} shared={} ({:?}) preview={:?}",
                    r.kind,
                    escape_terminal_text(&r.r_id),
                    r.part_path.as_deref().map(escape_terminal_text),
                    r.shared,
                    r.shared_sections,
                    r.text_preview.as_deref().map(escape_terminal_text)
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Executes `wordx header set` / `wordx footer set` with optional `--even-odd` toggle.
pub fn cmd_header_footer_set(
    input: &Path,
    output: Option<&Path>,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind_raw: &str,
    text: Option<&str>,
    align: Option<&str>,
    page_num: bool,
    num_pages: bool,
    style_ref: Option<&str>,
    title_pg: Option<bool>,
    even_odd: Option<bool>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_header_footer_set_with_even_odd(
        &mut pkg,
        section_idx,
        slot,
        kind_raw,
        text,
        align,
        page_num,
        num_pages,
        style_ref,
        title_pg,
        even_odd,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct SetCliReport {
        section_idx: usize,
        slot: HeaderFooterSlot,
        kind: HeaderFooterKind,
        r_id: String,
        part_path: String,
        created_new_part: bool,
        title_pg_enabled: bool,
        even_and_odd_enabled: bool,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = SetCliReport {
        section_idx: res.section_idx,
        slot: res.slot,
        kind: res.kind,
        r_id: res.r_id,
        part_path: res.part_path,
        created_new_part: res.created_new_part,
        title_pg_enabled: res.title_pg_enabled,
        even_and_odd_enabled: res.even_and_odd_enabled,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Set section {} {:?} ({:?}) -> {} ({}){}",
            out.section_idx,
            out.slot,
            out.kind,
            out.part_path,
            out.r_id,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_header_footer_unlink(
    input: &Path,
    output: Option<&Path>,
    section_idx: usize,
    slot: HeaderFooterSlot,
    kind_raw: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_header_footer_unlink(&mut pkg, section_idx, slot, kind_raw)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct UnlinkCliReport {
        section_idx: usize,
        slot: HeaderFooterSlot,
        kind: HeaderFooterKind,
        old_r_id: Option<String>,
        old_part_path: Option<String>,
        new_r_id: String,
        new_part_path: String,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = UnlinkCliReport {
        section_idx: res.section_idx,
        slot: res.slot,
        kind: res.kind,
        old_r_id: res.old_r_id,
        old_part_path: res.old_part_path,
        new_r_id: res.new_r_id,
        new_part_path: res.new_part_path,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Unlinked section {} {:?} ({:?}) -> {} ({}){}",
            out.section_idx,
            out.slot,
            out.kind,
            out.new_part_path,
            out.new_r_id,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_math_with_scope(
    input: &Path,
    output: Option<&Path>,
    all: bool,
    include_tables: bool,
    range: Option<&str>,
    anchor: Option<&str>,
    scope_query: &ScopeQuery,
    font: &str,
    fix_minus: bool,
    normalize_sty: bool,
    only_minus: bool,
    upright_tokens: &[String],
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = pkg.read_part_string("word/styles.xml").ok();
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let scope = if !all && range.is_none() && anchor.is_none() && scope_query.is_empty() {
        None
    } else {
        Some(resolve_format_scope(
            &doc_xml,
            styles_xml.as_deref(),
            &idx,
            all,
            include_tables,
            range,
            anchor,
            scope_query,
        )?)
    };
    let opts = MathFormatOptions {
        font: font.to_string(),
        fix_minus,
        normalize_sty,
        only_minus,
        upright_tokens: upright_tokens
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
    };
    let (updated, report) =
        format_math_in_scope(&doc_xml, styles_xml.as_deref(), scope.as_ref(), &opts)
            .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct MathCliReport {
        report: MathFormatReport,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = MathCliReport {
        report,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let patched_note = if out.report.patched_paras.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = out
                .report
                .patched_paras
                .iter()
                .map(|p| format!("p{p}"))
                .collect();
            format!(", patched_paras=[{}]", list.join(","))
        };
        println!(
            "{prefix} Normalized math ({} block(s), {} run(s)): font='{}' (updated={}, inserted={}), sty={}, runs_split={}, minus_fixed={}{}{}",
            out.report.math_blocks_scanned,
            out.report.runs_scanned,
            escape_terminal_text(&out.report.font),
            out.report.fonts_updated,
            out.report.fonts_inserted,
            out.report.sty_normalized,
            out.report.runs_split,
            out.report.minus_fixed,
            patched_note,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
        for warn in &out.report.warnings {
            println!("[WARN] {}", escape_terminal_text(warn));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct FormatCompatReport {
    pub mode_before: Option<u32>,
    pub mode_after: Option<u32>,
    pub changed: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_format_compat(
    input: &Path,
    output: Option<&Path>,
    upgrade: Option<u32>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let settings_existed = pkg.has_part("word/settings.xml");
    let settings_xml = if settings_existed {
        Some(
            pkg.read_part_string("word/settings.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let Some(target_mode) = upgrade else {
        let mode_before = settings_xml.as_deref().and_then(parse_compatibility_mode);
        let rep = FormatCompatReport {
            mode_before,
            mode_after: mode_before,
            changed: false,
            dry_run: false,
            destination: None,
        };
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else if let Some(m) = rep.mode_before {
            println!("[OK] Word compatibilityMode={m}");
        } else {
            println!("[OK] Word compatibilityMode is unset");
        }
        return Ok(());
    };

    let (updated_settings, mode_before, changed) =
        upgrade_compatibility_mode_in_settings(settings_xml.as_deref(), target_mode)
            .map_err(|e| e.to_string())?;
    if (!dry_run || commit.diff) && changed {
        pkg.set_part_string("word/settings.xml", &updated_settings);
        if !settings_existed {
            ensure_settings_part_registered(&mut pkg)?;
        }
    }
    let save_rep = if changed || output.is_some() || has_if_match {
        commit_package(&mut pkg, input, dest, false, commit)?
    } else {
        None
    };
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let rep = FormatCompatReport {
        mode_before,
        mode_after: Some(target_mode),
        changed,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} compatibilityMode: {:?} -> {:?} (changed={}){}",
            rep.mode_before,
            rep.mode_after,
            rep.changed,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_format_watermark(
    pkg: &mut DocxPackage,
    text: Option<&str>,
    color: &str,
    angle: i32,
    font: &str,
    size_pt: u16,
    clear: bool,
    section: Option<usize>,
) -> Result<WatermarkResult, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg
        .read_part_string("word/_rels/document.xml.rels")
        .unwrap_or_else(|_| {
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
        });
    let ct_xml = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;
    let part_names = pkg.part_names();
    let mut parts = BTreeMap::new();
    for p in &part_names {
        if ((p.starts_with("word/header") && p.ends_with(".xml")) || p == "word/settings.xml")
            && let Ok(xml) = pkg.read_part_string(p)
        {
            parts.insert(p.clone(), xml);
        }
    }

    let spec = WatermarkSpec {
        text: text.unwrap_or_default().to_string(),
        color: color.to_string(),
        angle,
        font: font.to_string(),
        size_pt,
        clear,
        section,
    };
    let res = apply_watermark(&doc_xml, &rels_xml, &ct_xml, &part_names, &parts, &spec)
        .map_err(|e| e.to_string())?;

    if let Some(ref updated_doc) = res.updated_doc_xml {
        pkg.set_part_string("word/document.xml", updated_doc);
    }
    for (p, xml) in &res.updated_parts {
        pkg.set_part_string(p, xml);
    }
    if let Some(ref ct) = res.updated_content_types_xml {
        pkg.set_part_string("[Content_Types].xml", ct);
    }
    if let Some(ref rels) = res.updated_rels_xml {
        pkg.set_part_string("word/_rels/document.xml.rels", rels);
    }

    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_watermark(
    input: &Path,
    output: Option<&Path>,
    text: Option<&str>,
    color: &str,
    angle: i32,
    font: &str,
    size_pt: u16,
    clear: bool,
    section: Option<usize>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let report =
        apply_format_watermark(&mut pkg, text, color, angle, font, size_pt, clear, section)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct WatermarkCliReport {
        #[serde(flatten)]
        report: WatermarkResult,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = WatermarkCliReport {
        report,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} {} watermark across {} section(s) (parts: {}){}",
            if out.report.cleared {
                "Cleared"
            } else {
                "Applied"
            },
            out.report.sections_updated.len(),
            escape_terminal_text(&out.report.updated_header_parts.join(", ")),
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_format_page_border(
    pkg: &mut DocxPackage,
    style_raw: &str,
    color: &str,
    sz: u32,
    space: u32,
    offset_from: Option<&str>,
    clear: bool,
    section: Option<usize>,
) -> Result<PageBorderResult, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let style = PageBorderStyle::parse(style_raw).map_err(|e| e.to_string())?;
    let spec = PageBorderSpec {
        style,
        color: color.to_string(),
        sz,
        space,
        offset_from: offset_from.map(str::to_string),
        clear,
        section,
    };
    let res = set_page_border(&doc_xml, &spec).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_page_border(
    input: &Path,
    output: Option<&Path>,
    style_raw: &str,
    color: &str,
    sz: u32,
    space: u32,
    offset_from: Option<&str>,
    clear: bool,
    section: Option<usize>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let report = apply_format_page_border(
        &mut pkg,
        style_raw,
        color,
        sz,
        space,
        offset_from,
        clear,
        section,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct PageBorderCliReport {
        #[serde(flatten)]
        report: PageBorderResult,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = PageBorderCliReport {
        report,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} {} page border across {} section(s){}",
            if out.report.cleared {
                "Cleared"
            } else {
                "Applied"
            },
            out.report.sections_updated.len(),
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tri_bool_and_outline_level_options() {
        assert_eq!(parse_tri_bool("true"), Ok(Some(true)));
        assert_eq!(parse_tri_bool("1"), Ok(Some(true)));
        assert_eq!(parse_tri_bool("false"), Ok(Some(false)));
        assert_eq!(parse_tri_bool("0"), Ok(Some(false)));
        assert_eq!(parse_tri_bool("clear"), Ok(None));
        assert_eq!(parse_tri_bool("none"), Ok(None));
        assert!(parse_tri_bool("maybe").is_err());

        assert_eq!(parse_outline_level_opt("0"), Ok(Some(0)));
        assert_eq!(parse_outline_level_opt("9"), Ok(Some(9)));
        assert_eq!(parse_outline_level_opt("body"), Ok(Some(9)));
        assert_eq!(parse_outline_level_opt("clear"), Ok(None));
        assert!(parse_outline_level_opt("10").is_err());
        assert!(parse_outline_level_opt("abc").is_err());
    }

    #[test]
    fn toc_with_opts_toc_styles_and_clean_outline_respect_quiet_open_and_zero_touch() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fmt_toc_outline");
        let dir = _dir_guard.path();
        let path = dir.join("toc.docx");

        crate::commands::apply_new(&path, "blank", "a4", Some("TOC"), Some("Author"), false)
            .unwrap();
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:r><w:t>Front</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Stray outline prose</w:t></w:r></w:p>"#,
                    r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#,
                ),
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        // 1. clean-outline removes stray inline outlineLvl while preserving Heading1
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let clean_rep = apply_format_clean_outline(&mut pkg, false).unwrap();
            assert_eq!(clean_rep.cleaned_count, 1);
            assert_eq!(pkg.modified_part_names(), vec!["word/document.xml"]);
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

            // Second run is zero-touch
            let mut pkg2 = DocxPackage::open(&path).unwrap();
            let clean_rep2 = apply_format_clean_outline(&mut pkg2, false).unwrap();
            assert_eq!(clean_rep2.cleaned_count, 0);
            assert!(pkg2.modified_part_names().is_empty());
        }

        // 2. format toc with populate + wrap_sdt + harden_styles defaults to quiet-open
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let rep = apply_format_toc_with_opts(
                &mut pkg,
                "toc",
                Some("p0"),
                Some("Contents"),
                &FormatTocOptions {
                    levels: Some("1-3".to_string()),
                    label: None,
                    populate: true,
                    wrap_sdt: true,
                    harden_styles: true,
                    update_fields_on_open: false,
                },
            )
            .unwrap();
            assert!(rep.populated);
            assert!(rep.wrap_sdt);
            assert!(rep.styles_hardened);
            assert!(!rep.update_fields_enabled);
            let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
            assert!(doc_xml.contains("<w:sdt>"));
            assert!(doc_xml.contains("Introduction"));
            assert!(
                !pkg.has_part("word/settings.xml")
                    || !pkg
                        .read_part_string("word/settings.xml")
                        .unwrap()
                        .contains("updateFields")
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

            // Re-running toc-styles when already hardened is zero-touch
            let mut pkg2 = DocxPackage::open(&path).unwrap();
            let ts_rep = apply_format_toc_styles(&mut pkg2, None, None, None, false).unwrap();
            assert_eq!(ts_rep.updated_styles.len() + ts_rep.created_styles.len(), 0);
            assert!(pkg2.modified_part_names().is_empty());
        }

        // 3. Opt-in update_fields_on_open enables <w:updateFields w:val="true"/>
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let rep = apply_format_toc_with_opts(
                &mut pkg,
                "tof",
                Some("p0"),
                None,
                &FormatTocOptions {
                    label: Some("Extended Data Fig.".to_string()),
                    update_fields_on_open: true,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(rep.update_fields_enabled);
            let settings_xml = pkg.read_part_string("word/settings.xml").unwrap();
            assert!(settings_xml.contains(r#"<w:updateFields w:val="true"/>"#));
        }
    }

    #[test]
    fn format_bib_style_hardens_and_is_zero_touch_when_unchanged() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_bib_style_test");
        let dir = _dir_guard.path();
        let path = dir.join("bib.docx");

        crate::commands::apply_new(
            &path,
            "blank",
            "a4",
            Some("BibStyle"),
            Some("Tester"),
            false,
        )
        .unwrap();

        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let opts = FormatBibStyleOptions {
                latin_font: Some("Times New Roman".to_string()),
                cjk_font: Some("SimSun".to_string()),
                hanging_indent: Some("420".to_string()),
                ..Default::default()
            };
            let rep = apply_format_bib_style(&mut pkg, &opts).unwrap();
            assert_eq!(rep.styles_updated + rep.styles_created, 1);
            assert_eq!(rep.hanging_twips, 420);
            assert!(
                !pkg.has_part("word/settings.xml")
                    || !pkg
                        .read_part_string("word/settings.xml")
                        .unwrap()
                        .contains("updateFields")
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        // Second pass must be zero-touch
        {
            let mut pkg2 = DocxPackage::open(&path).unwrap();
            let opts = FormatBibStyleOptions {
                latin_font: Some("Times New Roman".to_string()),
                cjk_font: Some("SimSun".to_string()),
                hanging_indent: Some("420".to_string()),
                ..Default::default()
            };
            let rep2 = apply_format_bib_style(&mut pkg2, &opts).unwrap();
            assert_eq!(rep2.styles_updated, 0);
            assert_eq!(rep2.styles_created, 0);
            assert!(pkg2.modified_part_names().is_empty());
        }
    }

    #[test]
    fn build_para_scope_and_cli_format_options_wire_list_pt_and_clear_char_spacing() {
        match build_para_scope(20, false, false, None, Some("p0,p2"), None, None).unwrap() {
            ParaScope::List(sels) => {
                assert!(matches!(
                    sels.as_slice(),
                    [ParaSelector::Index(0), ParaSelector::Index(2)]
                ));
            }
            other => panic!("expected ParaScope::List, got {other:?}"),
        }
        match build_para_scope(20, false, false, None, Some("p10, id:ABCD1234"), None, None)
            .unwrap()
        {
            ParaScope::List(sels) => {
                assert_eq!(sels.len(), 2);
                assert!(matches!(sels[0], ParaSelector::Index(10)));
                assert!(matches!(&sels[1], ParaSelector::ParaId(id) if id == "ABCD1234"));
            }
            other => panic!("expected ParaScope::List, got {other:?}"),
        }
        assert!(matches!(
            build_para_scope(20, false, false, None, Some("p10"), None, None).unwrap(),
            ParaScope::Single(ParaSelector::Index(10))
        ));
        for bad in ["p10,", ",p10", "p10,,p13", ","] {
            assert!(
                build_para_scope(20, false, false, None, Some(bad), None, None).is_err(),
                "expected error for --para '{bad}'"
            );
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fmt_spacing");
        let dir = _dir_guard.path();
        let path = dir.join("fmt.docx");
        crate::commands::apply_new(&path, "blank", "a4", Some("Fmt"), Some("Tester"), false)
            .unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:rPr><w:spacing w:val="20"/><w:w w:val="80"/></w:rPr><w:t>First</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Second</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:rPr><w:spacing w:val="15"/></w:rPr><w:t>Third</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        cmd_format_text_with_opts(
            &path,
            None,
            false,
            false,
            None,
            Some("p0,p2"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            true,
            false,
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        cmd_format_para_with_opts(
            &path,
            None,
            false,
            false,
            Some("p1-p2"),
            None,
            None,
            None,
            None,
            None,
            Some("0pt"),
            Some("6pt"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_after = DocxPackage::open(&path).unwrap();
        let xml = pkg_after.read_part_string("word/document.xml").unwrap();
        assert!(!xml.contains("<w:spacing w:val="));
        assert!(!xml.contains("<w:w w:val="));
        assert!(xml.contains(r#"w:before="0""#));
        assert!(xml.contains(r#"w:after="120""#));
    }

    #[test]
    fn format_replace_font_clean_unused_fonts_and_bib_style_size_keep_next_idempotent() {
        // 1. parse_replace_font_spec validates FROM=TO
        assert_eq!(
            parse_replace_font_spec("OldFont=SimSun").unwrap(),
            ("OldFont".to_string(), "SimSun".to_string())
        );
        for bad in [
            "",
            "NoEquals",
            "=SimSun",
            "OldFont=",
            "  =SimSun",
            "OldFont=  ",
        ] {
            assert!(
                parse_replace_font_spec(bad).is_err(),
                "expected invalid replace-font spec '{bad}'"
            );
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fmt_fonts_bib_test");
        let dir = _dir_guard.path();
        let path = dir.join("doc.docx");
        crate::commands::apply_new(
            &path,
            "blank",
            "a4",
            Some("FmtFontsBib"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="OldFont" w:eastAsia="OldFont"/></w:rPr><w:t>Body</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>参考文献</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:rPr><w:sz w:val="21"/><w:szCs w:val="21"/></w:rPr><w:t>[1] 赵明, 王伟. 模拟研究[J]. 科学通报, 2024, 69(1): 1-10.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:rPr><w:sz w:val="21"/><w:szCs w:val="21"/></w:rPr><w:t>Zhao M, Wang W. Synthetic study[J]. Chinese Science Bulletin, 2024, 69(1): 1-10.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/styles.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:eastAsia="OldFont"/></w:rPr></w:style>"#,
                r#"</w:styles>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="OldFont"/></w:rPr><w:t>Header</w:t></w:r></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="1" w:author="Tester"><w:p><w:r><w:rPr><w:rFonts w:eastAsia="OldFont"/></w:rPr><w:t>Comment</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        pkg.set_part_string(
            "word/fontTable.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:font w:name="OldFont"/>"#,
                r#"<w:font w:name="UnusedGhostFont"><w:embedRegular r:id="rIdGhost"/></w:font>"#,
                r#"</w:fonts>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/fontTable.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rIdGhost" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/font1.odttf"/>"#,
                r#"</Relationships>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        // 2. format text --replace-font renames across body, styles, header, and fontTable
        cmd_format_text_with_opts(
            &path,
            None,
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            false,
            Some("OldFont=SimSun"),
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let pkg_rf = DocxPackage::open(&path).unwrap();
        assert!(
            !pkg_rf
                .read_part_string("word/document.xml")
                .unwrap()
                .contains("OldFont")
        );
        assert!(
            pkg_rf
                .read_part_string("word/styles.xml")
                .unwrap()
                .contains("SimSun")
        );
        assert!(
            pkg_rf
                .read_part_string("word/header1.xml")
                .unwrap()
                .contains("SimSun")
        );
        assert!(
            pkg_rf
                .read_part_string("word/comments.xml")
                .unwrap()
                .contains("SimSun")
        );
        assert!(
            !pkg_rf
                .read_part_string("word/comments.xml")
                .unwrap()
                .contains("OldFont")
        );
        assert!(
            pkg_rf
                .read_part_string("word/fontTable.xml")
                .unwrap()
                .contains(r#"w:name="SimSun""#)
        );

        // 3. format fonts --clean-unused removes UnusedGhostFont and orphaned rel, idempotent on 2nd run
        cmd_format_fonts_clean(&path, None, CommitOptions::default(), false).unwrap();
        let mut pkg_clean = DocxPackage::open(&path).unwrap();
        let ft_after = pkg_clean.read_part_string("word/fontTable.xml").unwrap();
        assert!(!ft_after.contains("UnusedGhostFont"), "{ft_after}");
        assert!(ft_after.contains("SimSun"), "{ft_after}");
        let rels_after = pkg_clean
            .read_part_string("word/_rels/fontTable.xml.rels")
            .unwrap();
        assert!(!rels_after.contains("rIdGhost"), "{rels_after}");
        let clean2 = apply_clean_unused_fonts(&mut pkg_clean, false).unwrap();
        assert!(clean2.removed_fonts.is_empty());
        assert_eq!(clean2.removed_rels, 0);
        assert!(pkg_clean.modified_part_names().is_empty());

        // 4. format bib-style --size 六号 --keep-next-bilingual applies 15 half-pt + keepNext & is idempotent
        let bib_opts = FormatBibStyleOptions {
            latin_font: Some("Times New Roman".to_string()),
            cjk_font: Some("SimSun".to_string()),
            hanging_indent: Some("420".to_string()),
            size: Some("六号".to_string()),
            keep_next_bilingual: true,
            ..Default::default()
        };
        cmd_format_bib_style(&path, None, &bib_opts, CommitOptions::default(), false).unwrap();
        let mut pkg_bib = DocxPackage::open(&path).unwrap();
        let styles_bib = pkg_bib.read_part_string("word/styles.xml").unwrap();
        assert!(styles_bib.contains(r#"w:sz w:val="15""#), "{styles_bib}");
        let doc_bib = pkg_bib.read_part_string("word/document.xml").unwrap();
        assert!(doc_bib.contains(r#"w:sz w:val="15""#), "{doc_bib}");
        assert!(doc_bib.contains("<w:keepNext/>"), "{doc_bib}");

        // Second pass must be zero-touch
        let full2 = apply_format_bib_style_full(&mut pkg_bib, &bib_opts).unwrap();
        assert_eq!(full2.total_changes(), 0, "{full2:?}");
        assert!(pkg_bib.modified_part_names().is_empty());
    }

    #[test]
    fn format_compat_clear_tabs_and_scoped_math() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fmt_compat_tabs_math");
        let dir = _dir_guard.path();
        let path = dir.join("doc.docx");
        crate::commands::apply_new(&path, "blank", "a4", Some("Compat"), Some("Tester"), false)
            .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>Tab para</w:t></w:r></w:p>"#,
                r#"<w:p><m:oMath><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>x</m:t></m:r></m:oMath></w:p>"#,
                r#"<w:p><m:oMath><m:r><m:t>y-z</m:t></m:r></m:oMath></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        // clear-tabs + atleast:18pt + 560tw indent
        let sq_tab = ScopeQuery {
            paras: vec!["p0".to_string()],
            ..Default::default()
        };
        cmd_format_para_with_scope(
            &path,
            None,
            false,
            false,
            None,
            None,
            &sq_tab,
            None,
            Some("atleast:18pt"),
            None,
            None,
            Some("560tw"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            true,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        // scoped format math on p2 only leaves p1 untouched
        let sq_math = ScopeQuery {
            paras: vec!["p2".to_string()],
            ..Default::default()
        };
        cmd_format_math_with_scope(
            &path,
            None,
            false,
            false,
            None,
            None,
            &sq_math,
            "Cambria Math",
            true,
            true,
            false,
            &[],
            CommitOptions::default(),
            false,
        )
        .unwrap();

        // compat upgrade -> 15
        cmd_format_compat(&path, None, Some(15), CommitOptions::default(), false).unwrap();

        let pkg_after = DocxPackage::open(&path).unwrap();
        let doc_after = pkg_after.read_part_string("word/document.xml").unwrap();
        assert!(!doc_after.contains("<w:tabs>"), "{doc_after}");
        assert!(doc_after.contains(r#"w:lineRule="atLeast""#), "{doc_after}");
        assert!(doc_after.contains(r#"w:line="360""#), "{doc_after}");
        assert!(doc_after.contains(r#"w:firstLine="560""#), "{doc_after}");
        // p1 still has m:sty="p" because only p2 was scoped
        assert!(doc_after.contains(r#"<m:sty m:val="p"/>"#), "{doc_after}");
        // p2 got U+2212 minus and Cambria Math
        assert!(doc_after.contains("y\u{2212}z"), "{doc_after}");
        assert!(
            doc_after.contains(r#"w:ascii="Cambria Math""#),
            "{doc_after}"
        );
        let settings_after = pkg_after.read_part_string("word/settings.xml").unwrap();
        assert_eq!(parse_compatibility_mode(&settings_after), Some(15));
    }

    #[test]
    fn cmd_format_math_upright_tokens_and_fix_minus_warning() {
        let dir = crate::config::TempDirGuard::create_unique("wordx_format_math_upright");
        let path = dir.path().join("math_upright.docx");
        crate::commands::apply_new(&path, "blank", "a4", Some("Math Upright"), None, true).unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><m:oMath><m:r><m:t>x+SH-LH+c</m:t></m:r><m:r><m:t>lat-p</m:t></m:r></m:oMath></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // First pass with fix_minus=false and upright_tokens=["c"] splits run and retains ASCII '-'
        cmd_format_math_with_scope(
            &path,
            None,
            true,
            false,
            None,
            None,
            &ScopeQuery::default(),
            "Cambria Math",
            false,
            true,
            false,
            &["c".to_string()],
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_mid = DocxPackage::open(&path).unwrap();
        let doc_mid = pkg_mid.read_part_string("word/document.xml").unwrap();
        assert!(doc_mid.contains(r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>c</m:t></m:r>"#), "{doc_mid}");
        assert!(doc_mid.contains("<m:t>-</m:t>"), "{doc_mid}");
        assert!(doc_mid.contains("<m:t>lat-p</m:t>"), "{doc_mid}");

        // Second pass with fix_minus=true fixes the split '-' run to U+2212 while leaving lat-p intact
        cmd_format_math_with_scope(
            &path,
            None,
            true,
            false,
            None,
            None,
            &ScopeQuery::default(),
            "Cambria Math",
            true,
            true,
            false,
            &["c".to_string()],
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_after = DocxPackage::open(&path).unwrap();
        let doc_after = pkg_after.read_part_string("word/document.xml").unwrap();
        assert!(
            doc_after.contains("<m:t>− </m:t>") || doc_after.contains("<m:t>−</m:t>"),
            "{doc_after}"
        );
        assert!(doc_after.contains("<m:t>lat-p</m:t>"), "{doc_after}");
        assert!(wordx_omml::lint_omml(&doc_after).is_empty());
    }

    #[test]
    fn cmd_format_math_only_minus_and_italic_products() {
        let dir = crate::config::TempDirGuard::create_unique("wordx_format_math_only_minus");
        let path = dir.path().join("math_only_minus.docx");
        crate::commands::apply_new(&path, "blank", "a4", Some("Math Only Minus"), None, true)
            .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><m:oMath>"#,
                r#"<m:r><m:rPr><m:sty m:val="plain"/></m:rPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>sin</m:t></m:r>"#,
                r#"<m:r><m:t>LP</m:t></m:r><m:r><m:t>=</m:t></m:r><m:r><m:t>Q</m:t></m:r><m:r><m:t>+</m:t></m:r><m:r><m:t>H</m:t></m:r>"#,
                r#"<m:r><m:t>LE</m:t></m:r><m:r><m:t>≈</m:t></m:r><m:r><m:t>LH</m:t></m:r>"#,
                r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>v</m:t></m:r><m:r><m:t>'</m:t></m:r><m:r><m:t>T</m:t></m:r><m:r><m:t>'</m:t></m:r></m:sub></m:sSub>"#,
                r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>Q</m:t></m:r></m:sub></m:sSub>"#,
                r#"<m:r><m:t>x-y</m:t></m:r>"#,
                r#"</m:oMath></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // First: only_minus=true fixes ASCII '-' -> '−' without mutating <m:sty> or <w:rFonts>.
        cmd_format_math_with_scope(
            &path,
            None,
            true,
            false,
            None,
            None,
            &ScopeQuery::default(),
            "Cambria Math",
            true,
            true,
            true,
            &[],
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let doc_om = DocxPackage::open(&path)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(doc_om.contains("<m:t>x\u{2212}y</m:t>"), "{doc_om}");
        assert!(doc_om.contains(r#"<m:sty m:val="plain"/>"#), "{doc_om}");
        assert!(doc_om.contains(r#"w:ascii="Times New Roman""#), "{doc_om}");
        assert!(!doc_om.contains(r#"<m:sty m:val="p"/>"#), "{doc_om}");

        // Second: normal pass (only_minus=false) upgrades fonts and operators, while keeping LP, LE, LH, T, Q italic.
        cmd_format_math_with_scope(
            &path,
            None,
            true,
            false,
            None,
            None,
            &ScopeQuery::default(),
            "Cambria Math",
            true,
            true,
            false,
            &[],
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let doc_after = DocxPackage::open(&path)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        for var_tok in ["LP", "LE", "LH", "T", "Q"] {
            assert!(
                !doc_after.contains(&format!(r#"<m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{var_tok}</m:t>"#)),
                "{var_tok} should stay italic: {doc_after}"
            );
        }
        assert!(doc_after.contains(r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>=</m:t></m:r>"#));
    }

    #[test]
    fn format_bib_style_clears_first_line_chars_and_normalizes_ppr_rpr_without_size_or_keep_next() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_bib_first_line_chars_test");
        let dir = _dir_guard.path();
        let path = dir.join("bib_first_line_chars.docx");
        crate::commands::apply_new(
            &path,
            "blank",
            "a4",
            Some("BibFirstLine"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:pPr><w:ind w:firstLine="420" w:firstLineChars="200"/></w:pPr><w:r><w:t>Body text.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:firstLine="420" w:firstLineChars="200"/><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="等线"/><w:sz w:val="24"/></w:rPr></w:pPr><w:r><w:t>[1] Author A. Title. Journal, 2024.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let opts = FormatBibStyleOptions {
            latin_font: Some("Times New Roman".to_string()),
            cjk_font: Some("SimSun".to_string()),
            hanging_indent: Some("420".to_string()),
            size: None,
            keep_next_bilingual: false,
            ..Default::default()
        };
        let mut pkg1 = DocxPackage::open(&path).unwrap();
        let full1 = apply_format_bib_style_full(&mut pkg1, &opts).unwrap();
        let p_rep = full1.paragraphs.as_ref().expect("paragraphs report");
        assert_eq!(p_rep.first_line_cleared, 1, "{p_rep:?}");
        assert_eq!(p_rep.ppr_rpr_normalized, 1, "{p_rep:?}");
        assert!(full1.total_changes() >= 2);
        commit_package(&mut pkg1, &path, &path, false, CommitOptions::default()).unwrap();

        let mut pkg2 = DocxPackage::open(&path).unwrap();
        let doc2 = pkg2.read_part_string("word/document.xml").unwrap();
        // Body paragraph firstLineChars preserved; bib paragraph cleared & normalized
        assert!(doc2.contains(r#"<w:p><w:pPr><w:ind w:firstLine="420" w:firstLineChars="200"/></w:pPr><w:r><w:t>Body text.</w:t></w:r></w:p>"#));
        assert!(doc2.contains(r#"<w:ind w:hanging="420" w:left="420"/>"#));
        assert!(doc2.contains(r#"w:ascii="Times New Roman""#));
        assert!(doc2.contains(r#"w:eastAsia="SimSun""#));
        assert!(!doc2.contains("Calibri"));

        // Second pass must be zero-touch
        let full2 = apply_format_bib_style_full(&mut pkg2, &opts).unwrap();
        assert_eq!(full2.total_changes(), 0, "{full2:?}");
        assert!(pkg2.modified_part_names().is_empty());
    }

    #[test]
    fn format_para_tw_spacing_and_bib_style_no_backup() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fmt_tw_nobackup_test");
        let dir = _dir_guard.path();
        let para_path = dir.join("para_tw.docx");
        crate::commands::apply_new(
            &para_path,
            "blank",
            "a4",
            Some("ParaTw"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let mut para_pkg = DocxPackage::open(&para_path).unwrap();
        para_pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Hello spacing.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut para_pkg,
            &para_path,
            &para_path,
            false,
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
        )
        .unwrap();

        cmd_format_para_with_scope(
            &para_path,
            None,
            true,
            false,
            None,
            None,
            &ScopeQuery::default(),
            None,
            None,
            Some("160tw"),
            Some("240tw"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
            false,
        )
        .unwrap();
        let doc_xml = DocxPackage::open(&para_path)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(doc_xml.contains(r#"w:before="160""#), "{doc_xml}");
        assert!(doc_xml.contains(r#"w:after="240""#), "{doc_xml}");

        let bib_path = dir.join("bib_nobackup.docx");
        crate::commands::apply_new(
            &bib_path,
            "blank",
            "a4",
            Some("BibNoBackup"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let backup_path = wordx_pkg::session_backup_path(&bib_path);
        assert!(!backup_path.exists());

        let bib_opts = FormatBibStyleOptions {
            latin_font: Some("Times New Roman".to_string()),
            cjk_font: Some("SimSun".to_string()),
            create_zotero_bibliography: true,
            ..Default::default()
        };
        cmd_format_bib_style(
            &bib_path,
            None,
            &bib_opts,
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
            false,
        )
        .unwrap();
        assert!(
            !backup_path.exists(),
            "session_backup=false must not create backup"
        );

        let bib_opts2 = FormatBibStyleOptions {
            latin_font: Some("Arial".to_string()),
            cjk_font: Some("SimSun".to_string()),
            ..Default::default()
        };
        cmd_format_bib_style(
            &bib_path,
            None,
            &bib_opts2,
            CommitOptions {
                session_backup: true,
                ..CommitOptions::default()
            },
            false,
        )
        .unwrap();
        assert!(
            backup_path.is_file(),
            "session_backup=true must create backup"
        );
    }

    #[test]
    fn cli_format_page_gutter_mirror_even_odd_and_sections_inspect_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fmt_gutter_mirror_test");
        let dir = _dir_guard.path();
        let doc_path = dir.join("layout_gutter_mirror.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("LayoutGutterMirror"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Sec 0.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
                r#"<w:p><w:r><w:t>Sec 1.</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="0"/></w:sectPr>"#,
                r#"</w:body></w:document>"#
            ),
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
        )
        .unwrap();

        let no_backup = CommitOptions {
            session_backup: false,
            ..CommitOptions::default()
        };

        // 1. Set gutter on section 1 + enable mirror_margins + even_odd via cmd_format_page
        cmd_format_page(
            &doc_path,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("400tw"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(true),
            Some(true),
            Some(1),
            no_backup.clone(),
            true,
        )
        .unwrap();

        let pkg1 = DocxPackage::open(&doc_path).unwrap();
        let doc1 = pkg1.read_part_string("word/document.xml").unwrap();
        let settings1 = pkg1.read_part_string("word/settings.xml").unwrap();
        let idx1 = DocumentIndex::parse(&doc1).unwrap();
        let insp1 = inspect_formatting_with_settings(&doc1, Some(&settings1), &idx1, None).unwrap();
        assert_eq!(insp1.mirror_margins, Some(true));
        assert_eq!(insp1.even_and_odd_headers, Some(true));
        assert_eq!(insp1.page_layout.unwrap().margin_gutter_twips, Some(400));
        assert_eq!(insp1.sections[0].margins.gutter, Some(284));
        assert_eq!(insp1.sections[1].margins.gutter, Some(400));

        // Exercise human text output paths as well.
        cmd_format_sections(&doc_path, false).unwrap();
        cmd_format_sections(&doc_path, true).unwrap();
        cmd_format_inspect_with_scope(&doc_path, None, &ScopeQuery::default(), false).unwrap();
        cmd_format_inspect_with_scope(&doc_path, None, &ScopeQuery::default(), true).unwrap();

        // 2. Toggle even_odd off via cmd_format_page_num, then back on via cmd_header_footer_set
        cmd_format_page_num(
            &doc_path,
            None,
            1,
            Some("decimal"),
            Some(1),
            Some(true),
            Some(false),
            no_backup.clone(),
            false,
        )
        .unwrap();
        let settings2 = DocxPackage::open(&doc_path)
            .unwrap()
            .read_part_string("word/settings.xml")
            .unwrap();
        assert!(!parse_even_and_odd_headers(Some(&settings2)));
        assert!(parse_mirror_margins(Some(&settings2)));

        cmd_header_footer_set(
            &doc_path,
            None,
            0,
            HeaderFooterSlot::Footer,
            "default",
            Some("Page "),
            Some("center"),
            true,
            false,
            None,
            None,
            Some(true),
            no_backup.clone(),
            false,
        )
        .unwrap();
        let settings3 = DocxPackage::open(&doc_path)
            .unwrap()
            .read_part_string("word/settings.xml")
            .unwrap();
        assert!(parse_even_and_odd_headers(Some(&settings3)));

        // 3. Disable mirror_margins and even_odd via cmd_format_page
        cmd_format_page(
            &doc_path,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(false),
            Some(false),
            None,
            no_backup,
            false,
        )
        .unwrap();
        let settings4 = DocxPackage::open(&doc_path)
            .unwrap()
            .read_part_string("word/settings.xml")
            .unwrap();
        assert!(!parse_mirror_margins(Some(&settings4)));
        assert!(!parse_even_and_odd_headers(Some(&settings4)));
    }
}
