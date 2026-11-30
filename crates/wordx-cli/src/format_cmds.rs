use std::path::Path;

use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_review::{
    AlignKind, FormatPreset, IndentSpec, LineNumberMode, LineSpacingSpec, OrientationKind,
    PageLayoutSpec, PageNumberFormat, PaperKind, ParaFormatSpec, ParaScope, ParaSelector,
    StyleDef, StyleSpec, TextFormatSpec, TocKind, apply_paragraph_style, clear_direct_formatting,
    create_or_update_style, format_page, format_para, format_preset, format_text,
    insert_page_break, insert_toc_field, inspect_formatting, list_sections, list_styles,
    normalize_color, parse_font_size_pt, parse_length_twips, resolve_style_id,
    set_section_page_numbers, wrap_range_as_landscape_section,
};
use wordx_span::DocumentIndex;

use crate::commands::{CommitOptions, commit_package, parse_range};
use crate::figure_cmds::enable_update_fields_in_settings;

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
        return Err("must specify one scope: --all, --range, --para, --anchor, or --style".to_string());
    }
    if flags > 1 {
        return Err("specify only one scope among --all, --range, --para/--anchor, and --style".to_string());
    }

    if all {
        Ok(ParaScope::All { include_tables })
    } else if let Some(r) = range {
        let (s, e) = parse_range(Some(r), total)?;
        Ok(ParaScope::Range(s, e))
    } else if let Some(st) = style {
        Ok(ParaScope::Style(st.to_string()))
    } else {
        let sel = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        Ok(ParaScope::Single(sel))
    }
}

pub fn cmd_format_inspect(path: &Path, range: Option<&str>, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let range_tuple = if range.is_some() {
        Some(parse_range(range, idx.paragraphs.len())?)
    } else {
        None
    };

    let rep = inspect_formatting(&doc_xml, &idx, range_tuple).map_err(|e| e.to_string())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        if let Some(pg) = &rep.page_layout {
            println!(
                "Page: w={:?} h={:?} orient={} margins(T/B/L/R)={:?}/{:?}/{:?}/{:?} twips lineNums={:?}",
                pg.width_twips,
                pg.height_twips,
                pg.orientation,
                pg.margin_top_twips,
                pg.margin_bottom_twips,
                pg.margin_left_twips,
                pg.margin_right_twips,
                pg.line_numbers
            );
        }
        println!("Fonts: {:?}", rep.font_counts);
        println!("Sizes (pt): {:?}", rep.size_pt_counts);
        println!("Colors: {:?}", rep.color_counts);
        for p in rep.paragraphs.iter().take(30) {
            println!(
                "  [p{}] style={:?} align={:?} line={:?}({:?}) ind={:?} fonts={:?} sizes={:?} colors={:?}",
                p.index, p.style, p.align, p.line, p.line_rule, p.first_line, p.fonts, p.sizes_pt, p.colors
            );
        }
        if rep.paragraphs.len() > 30 {
            println!("  ... ({} more paragraphs; pass --range or --json)", rep.paragraphs.len() - 30);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_text(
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
    underline: Option<&str>,
    highlight: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let scope = build_para_scope(idx.paragraphs.len(), all, include_tables, range, para, anchor, style)?;

    let spec = TextFormatSpec {
        font: font.map(|s| s.to_string()),
        east_asia: east_asia.map(|s| s.to_string()),
        size_pt: size.map(parse_font_size_pt).transpose().map_err(|e| e.to_string())?,
        color: color.map(normalize_color).transpose().map_err(|e| e.to_string())?,
        bold,
        italic,
        underline: underline.map(|u| {
            let low = u.trim().to_ascii_lowercase();
            if low == "none" || low == "off" { None } else { Some(u.to_string()) }
        }),
        highlight: highlight.map(|h| {
            let low = h.trim().to_ascii_lowercase();
            if low == "none" || low == "off" { None } else { Some(h.to_string()) }
        }),
    };

    let (updated, rep) = format_text(&doc_xml, &idx, &scope, &spec).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?);
    } else if let Some(sr) = save_rep {
        println!("[OK] Formatted {} text run(s) -> {}", rep.items_updated, sr.destination.display());
    } else {
        println!("[DRY-RUN] Would format {} text run(s).", rep.items_updated);
    }
    Ok(())
}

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
    space_before: Option<f32>,
    space_after: Option<f32>,
    first_line: Option<&str>,
    hanging: Option<&str>,
    left_indent: Option<&str>,
    right_indent: Option<&str>,
    set_style: Option<&str>,
    keep_next: Option<bool>,
    keep_lines: Option<bool>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let scope = build_para_scope(idx.paragraphs.len(), all, include_tables, range, para, anchor, style)?;

    let spec = ParaFormatSpec {
        align: align.map(AlignKind::parse).transpose().map_err(|e| e.to_string())?,
        line_spacing: line_spacing.map(LineSpacingSpec::parse).transpose().map_err(|e| e.to_string())?,
        space_before_pt: space_before,
        space_after_pt: space_after,
        first_line: first_line.map(IndentSpec::parse).transpose().map_err(|e| e.to_string())?,
        hanging: hanging.map(IndentSpec::parse).transpose().map_err(|e| e.to_string())?,
        left_indent: left_indent.map(IndentSpec::parse).transpose().map_err(|e| e.to_string())?,
        right_indent: right_indent.map(IndentSpec::parse).transpose().map_err(|e| e.to_string())?,
        set_style: set_style.map(|s| s.to_string()),
        keep_next,
        keep_lines,
    };

    let (updated, rep) = format_para(&doc_xml, &idx, &scope, &spec).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?);
    } else if let Some(sr) = save_rep {
        println!("[OK] Formatted {} paragraph(s) -> {}", rep.items_updated, sr.destination.display());
    } else {
        println!("[DRY-RUN] Would format {} paragraph(s).", rep.items_updated);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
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
    line_numbers: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;

    let all_m = margin.map(parse_length_twips).transpose().map_err(|e| e.to_string())?;
    let spec = PageLayoutSpec {
        paper: paper.map(PaperKind::parse).transpose().map_err(|e| e.to_string())?,
        orientation: orientation.map(OrientationKind::parse).transpose().map_err(|e| e.to_string())?,
        margin_top: margin_top.map(parse_length_twips).transpose().map_err(|e| e.to_string())?.or(all_m),
        margin_bottom: margin_bottom.map(parse_length_twips).transpose().map_err(|e| e.to_string())?.or(all_m),
        margin_left: margin_left.map(parse_length_twips).transpose().map_err(|e| e.to_string())?.or(all_m),
        margin_right: margin_right.map(parse_length_twips).transpose().map_err(|e| e.to_string())?.or(all_m),
        line_numbers: line_numbers.map(LineNumberMode::parse).transpose().map_err(|e| e.to_string())?,
    };

    let (updated, rep) = format_page(&doc_xml, &spec).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?);
    } else if let Some(sr) = save_rep {
        println!("[OK] Updated {} section(s) page layout -> {}", rep.items_updated, sr.destination.display());
    } else {
        println!("[DRY-RUN] Would update {} section(s) page layout.", rep.items_updated);
    }
    Ok(())
}

pub fn cmd_format_preset(
    input: &Path,
    output: Option<&Path>,
    preset_name: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let preset = FormatPreset::parse(preset_name).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;

    let (updated, rep) = format_preset(&doc_xml, preset).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?);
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
    let sections = list_sections(&doc_xml).map_err(|e| e.to_string())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&sections).map_err(|e| e.to_string())?
        );
    } else {
        println!("Found {} section(s):", sections.len());
        for s in sections {
            println!(
                "  [section {} | {} | para={:?}] orient={} size={:?}x{:?} titlePg={} numFmt={:?} start={:?}",
                s.index,
                if s.is_body_trailing { "body" } else { "inline" },
                s.para_idx,
                s.orientation,
                s.width_twips,
                s.height_twips,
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

pub fn apply_format_page_break(pkg: &mut DocxPackage, after: &str) -> Result<(), String> {
    let sel = parse_flex_selector(after)?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated = insert_page_break(&doc_xml, &sel).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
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
    let rep = PageBreakReport {
        after: after.to_string(),
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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

pub fn apply_format_landscape(pkg: &mut DocxPackage, range: &str) -> Result<(usize, usize), String> {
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
    let rep = LandscapeReport {
        start_para: start_p,
        end_para: end_p,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_page_num(
    input: &Path,
    output: Option<&Path>,
    section_idx: usize,
    format: Option<&str>,
    restart_at: Option<u32>,
    title_pg: Option<bool>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_format_page_num(&mut pkg, section_idx, format, restart_at, title_pg)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct PageNumReport {
        section: usize,
        format: Option<String>,
        restart: Option<u32>,
        title_pg: Option<bool>,
        dry_run: bool,
        destination: Option<String>,
    }
    let rep = PageNumReport {
        section: section_idx,
        format: format.map(str::to_string),
        restart: restart_at,
        title_pg,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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
                s.style_id, s.style_type, s.name, s.based_on, s.is_default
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
    let has_style_props = font.is_some()
        || east_asia.is_some()
        || size_str.is_some()
        || bold.is_some()
        || italic.is_some()
        || color.is_some()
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
                size_pt: size_str
                    .map(parse_font_size_pt)
                    .transpose()
                    .map_err(|e| e.to_string())?,
                bold,
                italic,
                color: color
                    .map(normalize_color)
                    .transpose()
                    .map_err(|e| e.to_string())?,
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
            return Err("word/styles.xml not found in package; cannot define style properties".to_string());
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

    Ok(StyleSetReport {
        requested_style: requested_style.to_string(),
        resolved_style_id: resolved_id,
        style_updated: has_style_props,
        paragraphs_updated,
        dry_run: false,
        destination: None,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_format_style_set(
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
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_format_style_set(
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
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Style '{}' -> '{}' (style_updated={}, paragraphs_updated={}){}",
            rep.requested_style,
            rep.resolved_style_id,
            rep.style_updated,
            rep.paragraphs_updated,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_format_clear(pkg: &mut DocxPackage, range: &str) -> Result<usize, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (s, e) = parse_range(Some(range), idx.paragraphs.len())?;
    let updated = clear_direct_formatting(&doc_xml, s, e).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(e.saturating_sub(s))
}

pub fn cmd_format_clear(
    input: &Path,
    output: Option<&Path>,
    range: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let count = apply_format_clear(&mut pkg, range)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct ClearReport {
        range: String,
        paragraphs_cleared: usize,
        dry_run: bool,
        destination: Option<String>,
    }
    let rep = ClearReport {
        range: range.to_string(),
        paragraphs_cleared: count,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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

pub fn apply_format_toc(
    pkg: &mut DocxPackage,
    kind_raw: &str,
    after: Option<&str>,
    title: Option<&str>,
) -> Result<TocKind, String> {
    let kind = TocKind::parse(kind_raw).map_err(|e| e.to_string())?;
    let sel = match after.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => parse_flex_selector(a)?,
        None => ParaSelector::Index(0),
    };
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated = insert_toc_field(&doc_xml, &sel, kind, title).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    enable_update_fields_in_settings(pkg)?;
    Ok(kind)
}

pub fn cmd_format_toc(
    input: &Path,
    output: Option<&Path>,
    kind_raw: &str,
    after: Option<&str>,
    title: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let kind = apply_format_toc(&mut pkg, kind_raw, after, title)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct TocReport {
        kind: TocKind,
        dry_run: bool,
        destination: Option<String>,
    }
    let rep = TocReport {
        kind,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Inserted {:?} field (updateFields=true){}",
            rep.kind,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}
