use std::path::Path;

use wordx_pkg::DocxPackage;
use wordx_review::{
    AlignKind, FormatPreset, IndentSpec, LineNumberMode, LineSpacingSpec, OrientationKind,
    PageLayoutSpec, PaperKind, ParaFormatSpec, ParaScope, ParaSelector, TextFormatSpec,
    format_page, format_para, format_preset, format_text, inspect_formatting, normalize_color,
    parse_font_size_pt, parse_length_twips,
};
use wordx_span::DocumentIndex;

use crate::commands::{CommitOptions, commit_package, parse_range};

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
