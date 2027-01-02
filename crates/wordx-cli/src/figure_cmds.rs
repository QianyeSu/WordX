use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use wordx_cite::redact_home_path;
use wordx_pkg::{DocxPackage, SaveReport, sha256_file_hex, sha256_hex, validate_part_name};
use wordx_review::{
    AlignKind, CrossDocRenumberOptions, CrossDocRenumberReport, DanglingRef, EditOptions,
    FigureAuditExtendedOptions, FigureAuditReport, FigureCaptionOptions, FigureHAlign,
    FigureInsertOptions, FigureOverflowFixReport, FigurePropsReport, FigurePropsUpdate,
    FigureReorderReport, FigureScope, FigureSelector, FigureSyncReport, FigureWrapMode,
    ImageFormat, LinkXrefReport, NumberingMode, ParaScope, ParaSelector, RenumberReport,
    RenumberRule, RichMode, SourceMediaCandidate, TextFormatSpec, TocSyncReport, XrefOptions,
    XrefSyncReport, append_image_relationship, audit_figures_with_opts, build_drawing_xml,
    build_svg_drawing_xml_with_wrap, compute_target_emu_with_max_width, deduplicate_drawing_name,
    ensure_image_content_type, ensure_svg_content_type, fix_figure_margin_overflows, format_text,
    insert_figure_paragraph_with_opts, link_figure_xrefs_with_opts, list_figures, list_xrefs,
    next_drawing_ids_across_parts, next_media_paths, parse_font_size_pt, patch_drawing_dimensions,
    patch_figure_properties, read_image_info, renumber_cross_doc_mentions, renumber_figures,
    reorder_figures_by_label, replace_figure_media_in_drawing, resolve_paragraph,
    section_textwidth_emu, sync_figures_auto_with_opts, sync_native_xrefs, sync_toc_fields,
};
use wordx_span::{DocumentIndex, ensure_update_fields};

use wordx_span::decode_attr_lossy;

use crate::commands::{CommitOptions, commit_package};
use crate::output::{
    WriteHashes, emit_write_json, emit_write_json_with_hashes, escape_terminal_text,
};

fn rid_referenced_outside_drawing(
    doc_xml: &str,
    rid: &str,
    drawing_span: wordx_span::ByteSpan,
) -> bool {
    let mut reader = quick_xml::Reader::from_str(doc_xml);
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;
        if ev_start >= drawing_span.start && ev_end <= drawing_span.end {
            continue;
        }
        if let quick_xml::events::Event::Start(ref e) | quick_xml::events::Event::Empty(ref e) = ev
            && e.attributes().flatten().any(|a| {
                let k = a.key.as_ref();
                (k.starts_with("r:") || k == "o:relid") && decode_attr_lossy(&a).trim() == rid
            })
        {
            return true;
        }
    }
    false
}

fn resolve_rels_target_part(owner_part: &str, raw_target: &str) -> String {
    let clean = raw_target.trim().replace('\\', "/");
    if let Some(abs) = clean.strip_prefix('/') {
        return abs.to_string();
    }
    let mut stack: Vec<&str> = owner_part
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for seg in clean.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    stack.join("/")
}

fn rels_target_reference_count_in_pkg(pkg: &DocxPackage, media_part: &str) -> usize {
    let norm_part = media_part.trim().trim_start_matches('/');
    let rels_parts: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|p| p.ends_with(".rels"))
        .collect();
    let rels_refs: Vec<&str> = rels_parts.iter().map(String::as_str).collect();
    let Ok(batch) = pkg.read_parts_batch_strings(&rels_refs) else {
        return usize::MAX;
    };
    let mut count = 0usize;
    for (rels_part, rels_xml) in batch {
        let owner = wordx_review::source_part_for_rels(&rels_part).unwrap_or_default();
        let mut reader = quick_xml::Reader::from_str(&rels_xml);
        loop {
            match reader.read_event() {
                Ok(quick_xml::events::Event::Eof) | Err(_) => break,
                Ok(quick_xml::events::Event::Start(ref e))
                | Ok(quick_xml::events::Event::Empty(ref e))
                    if e.local_name().as_ref() == "Relationship"
                        && e.attributes().flatten().any(|a| {
                            a.key.as_ref() == "Target"
                                && resolve_rels_target_part(&owner, &decode_attr_lossy(&a))
                                    == norm_part
                        }) =>
                {
                    count += 1;
                }
                _ => {}
            }
        }
    }
    count
}

#[derive(Debug, Serialize)]
pub struct FigureListItem {
    pub index: usize,
    pub para_index: usize,
    pub blip_rid: Option<String>,
    pub media_target: Option<String>,
    pub name: Option<String>,
    pub descr: Option<String>,
    pub width_cm: Option<f64>,
    pub height_cm: Option<f64>,
    pub cx_emu: Option<u64>,
    pub cy_emu: Option<u64>,
    pub is_floating: bool,
    pub wrap_mode: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FigureActionReport {
    pub action: String,
    pub figure_index: usize,
    pub para_index: usize,
    pub media_path: String,
    pub rid: String,
    pub cx_emu: u64,
    pub cy_emu: u64,
    pub is_floating: bool,
    pub wrap_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h_align: Option<String>,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_figure_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let mut batch = pkg
        .read_parts_batch_strings(&["word/document.xml", "word/_rels/document.xml.rels"])
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .remove("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let rels_xml = batch.remove("word/_rels/document.xml.rels");
    let figs = list_figures(&doc_xml, rels_xml.as_deref()).map_err(|e| e.to_string())?;

    let items: Vec<FigureListItem> = figs
        .into_iter()
        .map(|f| FigureListItem {
            index: f.index,
            para_index: f.para_index,
            blip_rid: f.blip_rid,
            media_target: f.media_target,
            name: f.name,
            descr: f.descr,
            width_cm: f
                .cx_emu
                .map(|cx| ((cx as f64 / 360_000.0) * 100.0).round() / 100.0),
            height_cm: f
                .cy_emu
                .map(|cy| ((cy as f64 / 360_000.0) * 100.0).round() / 100.0),
            cx_emu: f.cx_emu,
            cy_emu: f.cy_emu,
            is_floating: f.is_floating,
            wrap_mode: f.wrap_mode,
        })
        .collect();

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else {
        println!("Found {} figure(s) in {}:", items.len(), path.display());
        for it in &items {
            println!(
                "  [fig {} | p{}] rid={} media={} size={:.2}x{:.2} cm{}",
                it.index,
                it.para_index,
                escape_terminal_text(it.blip_rid.as_deref().unwrap_or("-")),
                escape_terminal_text(it.media_target.as_deref().unwrap_or("-")),
                it.width_cm.unwrap_or(0.0),
                it.height_cm.unwrap_or(0.0),
                it.name
                    .as_deref()
                    .map(|n| format!(" ({})", escape_terminal_text(n)))
                    .unwrap_or_default()
            );
        }
    }
    Ok(())
}

pub fn apply_figure_replace(
    pkg: &mut DocxPackage,
    figure_idx: usize,
    image_path: &Path,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
) -> Result<FigureActionReport, String> {
    let image_bytes = fs::read(image_path)
        .map_err(|e| format!("failed reading {}: {e}", image_path.display()))?;
    let info = read_image_info(&image_bytes).map_err(|e| e.to_string())?;

    let mut batch = pkg
        .read_parts_batch_strings(&[
            "word/document.xml",
            "word/_rels/document.xml.rels",
            "[Content_Types].xml",
        ])
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .remove("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let rels_xml = batch
        .remove("word/_rels/document.xml.rels")
        .ok_or_else(|| "missing required OOXML part: word/_rels/document.xml.rels".to_string())?;
    let ct_xml = batch
        .remove("[Content_Types].xml")
        .ok_or_else(|| "missing required OOXML part: [Content_Types].xml".to_string())?;

    let figs = list_figures(&doc_xml, Some(&rels_xml)).map_err(|e| e.to_string())?;
    let fig = figs.get(figure_idx).ok_or_else(|| {
        format!(
            "figure index {figure_idx} out of range (document has {} figures)",
            figs.len()
        )
    })?;

    // Compute dimensions: if neither width_cm nor height_cm was specified and
    // existing figure has a width, preserve existing width and adapt height by aspect ratio.
    let max_width_emu = section_textwidth_emu(&doc_xml, Some(fig.para_index));
    let (cx_emu, cy_emu) = if width_cm.is_none() && height_cm.is_none() {
        if let Some(old_cx) = fig.cx_emu {
            let aspect = info.width_px as f64 / info.height_px as f64;
            let new_cy = ((old_cx as f64) / aspect).round().max(1.0) as u64;
            (old_cx, new_cy)
        } else {
            compute_target_emu_with_max_width(&info, None, None, max_width_emu)
        }
    } else {
        compute_target_emu_with_max_width(&info, width_cm, height_cm, max_width_emu)
    };

    let (ct2, ct_changed) = if info.format == ImageFormat::Svg {
        ensure_svg_content_type(&ct_xml).map_err(|e| e.to_string())?
    } else {
        ensure_image_content_type(&ct_xml, info.format.ext(), info.format.content_type())
            .map_err(|e| e.to_string())?
    };
    if ct_changed {
        pkg.set_part_string("[Content_Types].xml", &ct2);
    }

    let rid_use_count = fig
        .blip_rid
        .as_ref()
        .map(|rid| {
            figs.iter()
                .filter(|other| other.blip_rid.as_ref() == Some(rid))
                .count()
        })
        .unwrap_or(0);

    let same_ext = fig
        .media_target
        .as_deref()
        .and_then(|t| Path::new(t).extension().and_then(|e| e.to_str()))
        .is_some_and(|e| e.eq_ignore_ascii_case(info.format.ext()));

    let can_reuse_in_place = rid_use_count == 1
        && same_ext
        && fig
            .blip_rid
            .as_deref()
            .is_some_and(|rid| !rid_referenced_outside_drawing(&doc_xml, rid, fig.drawing_span))
        && fig
            .media_target
            .as_deref()
            .is_some_and(|mpath| rels_target_reference_count_in_pkg(pkg, mpath) <= 1);

    let (media_path, used_rid, updated_doc_after_rid, rels_latest) = if can_reuse_in_place
        && let (Some(mpath), Some(rid)) = (fig.media_target.clone(), fig.blip_rid.clone())
    {
        pkg.set_part_bytes(&mpath, image_bytes);
        let updated_doc =
            replace_figure_media_in_drawing(&doc_xml, fig, &rid, info.format == ImageFormat::Svg)
                .map_err(|e| e.to_string())?;
        (mpath, rid, updated_doc, rels_xml)
    } else {
        let names = pkg.part_names();
        let (mpath, rel_target) = next_media_paths(&names, info.format.ext());
        pkg.set_part_bytes(&mpath, image_bytes);
        let (rels2, new_rid) =
            append_image_relationship(&rels_xml, &rel_target).map_err(|e| e.to_string())?;
        pkg.set_part_string("word/_rels/document.xml.rels", &rels2);

        let updated_doc = replace_figure_media_in_drawing(
            &doc_xml,
            fig,
            &new_rid,
            info.format == ImageFormat::Svg,
        )
        .map_err(|e| e.to_string())?;
        (mpath, new_rid, updated_doc, rels2)
    };

    // Re-locate figure using already-loaded/updated rels XML to update extents without re-opening ZIP
    let figs_after =
        list_figures(&updated_doc_after_rid, Some(&rels_latest)).map_err(|e| e.to_string())?;
    let fig_after = figs_after
        .get(figure_idx)
        .ok_or_else(|| "figure index disappeared after rId update".to_string())?;
    let final_doc = patch_drawing_dimensions(&updated_doc_after_rid, fig_after, cx_emu, cy_emu)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &final_doc);

    Ok(FigureActionReport {
        action: "replace".to_string(),
        figure_index: figure_idx,
        para_index: fig_after.para_index,
        media_path,
        rid: used_rid,
        cx_emu,
        cy_emu,
        is_floating: fig_after.is_floating,
        wrap_mode: fig_after.wrap_mode.clone().unwrap_or_else(|| {
            if fig_after.is_floating {
                "anchor"
            } else {
                "inline"
            }
            .to_string()
        }),
        h_align: None,
        dry_run: false,
        destination: None,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn apply_figure_insert(
    pkg: &mut DocxPackage,
    image_path: &Path,
    para: Option<&str>,
    anchor: Option<&str>,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    caption: Option<&str>,
    descr: Option<&str>,
) -> Result<FigureActionReport, String> {
    apply_figure_insert_with_opts(
        pkg,
        image_path,
        para,
        anchor,
        width_cm,
        height_cm,
        caption,
        descr,
        FigureWrapMode::Inline,
        FigureHAlign::Center,
    )
}

/// Extended CLI options for `wordx figure insert`.
#[derive(Debug, Clone, Default)]
pub struct FigureInsertCliOptions<'a> {
    pub wrap: FigureWrapMode,
    pub h_align: FigureHAlign,
    pub name: Option<&'a str>,
    pub keep_with_caption: bool,
    pub caption_style: Option<&'a str>,
    pub caption_font: Option<&'a str>,
    pub caption_font_ea: Option<&'a str>,
    pub caption_size: Option<&'a str>,
    pub caption_bold: Option<bool>,
    pub caption_italic: Option<bool>,
    pub caption_align: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_figure_insert_with_opts(
    pkg: &mut DocxPackage,
    image_path: &Path,
    para: Option<&str>,
    anchor: Option<&str>,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    caption: Option<&str>,
    descr: Option<&str>,
    wrap: FigureWrapMode,
    h_align: FigureHAlign,
) -> Result<FigureActionReport, String> {
    apply_figure_insert_extended(
        pkg,
        image_path,
        para,
        anchor,
        width_cm,
        height_cm,
        caption,
        descr,
        &FigureInsertCliOptions {
            wrap,
            h_align,
            keep_with_caption: true,
            ..Default::default()
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_figure_insert_extended(
    pkg: &mut DocxPackage,
    image_path: &Path,
    para: Option<&str>,
    anchor: Option<&str>,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    caption: Option<&str>,
    descr: Option<&str>,
    cli_opts: &FigureInsertCliOptions<'_>,
) -> Result<FigureActionReport, String> {
    let wrap = cli_opts.wrap;
    let h_align = cli_opts.h_align;
    let caption_align = cli_opts
        .caption_align
        .map(AlignKind::parse)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or(AlignKind::Left);
    let caption_size_half_pt = cli_opts
        .caption_size
        .map(parse_font_size_pt)
        .transpose()
        .map_err(|e| e.to_string())?
        .map(|pt| (pt * 2.0).round() as u16);
    let insert_opts = FigureInsertOptions {
        wrap,
        h_align,
        keep_with_caption: cli_opts.keep_with_caption,
        caption: FigureCaptionOptions {
            align: caption_align,
            style_id: cli_opts.caption_style.map(str::to_string),
            font: cli_opts.caption_font.map(str::to_string),
            east_asia: cli_opts.caption_font_ea.map(str::to_string),
            size_half_pt: caption_size_half_pt,
        },
    };

    let image_bytes = fs::read(image_path)
        .map_err(|e| format!("failed reading {}: {e}", image_path.display()))?;
    let info = read_image_info(&image_bytes).map_err(|e| e.to_string())?;

    let names = pkg.part_names();
    let mut batch_targets: Vec<&str> = vec![
        "word/document.xml",
        "word/_rels/document.xml.rels",
        "[Content_Types].xml",
    ];
    if pkg.has_part("word/styles.xml") {
        batch_targets.push("word/styles.xml");
    }
    for part_name in &names {
        if ((part_name.starts_with("word/header") || part_name.starts_with("word/footer"))
            && part_name.ends_with(".xml"))
            || matches!(
                part_name.as_str(),
                "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
            )
        {
            batch_targets.push(part_name.as_str());
        }
    }
    let mut batch = pkg
        .read_parts_batch_strings(&batch_targets)
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .remove("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let rels_xml = batch
        .remove("word/_rels/document.xml.rels")
        .ok_or_else(|| "missing required OOXML part: word/_rels/document.xml.rels".to_string())?;
    let ct_xml = batch
        .remove("[Content_Types].xml")
        .ok_or_else(|| "missing required OOXML part: [Content_Types].xml".to_string())?;
    let styles_xml = batch.remove("word/styles.xml");

    let after_para_idx = if para.is_some() || anchor.is_some() {
        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
        let sel = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        let target = resolve_paragraph(&idx, &sel).map_err(|e| e.to_string())?;
        Some(target.index)
    } else {
        None
    };

    let max_width_emu = section_textwidth_emu(&doc_xml, after_para_idx);
    let (cx_emu, cy_emu) =
        compute_target_emu_with_max_width(&info, width_cm, height_cm, max_width_emu);

    let (ct2, ct_changed) = if info.format == ImageFormat::Svg {
        ensure_svg_content_type(&ct_xml).map_err(|e| e.to_string())?
    } else {
        ensure_image_content_type(&ct_xml, info.format.ext(), info.format.content_type())
            .map_err(|e| e.to_string())?
    };
    if ct_changed {
        pkg.set_part_string("[Content_Types].xml", &ct2);
    }

    let (media_path, rel_target) = next_media_paths(&names, info.format.ext());
    pkg.set_part_bytes(&media_path, image_bytes);

    let (rels2, rid) =
        append_image_relationship(&rels_xml, &rel_target).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/_rels/document.xml.rels", &rels2);

    let extra_parts: Vec<String> = batch
        .into_iter()
        .filter(|(k, _)| {
            ((k.starts_with("word/header") || k.starts_with("word/footer")) && k.ends_with(".xml"))
                || matches!(
                    k.as_str(),
                    "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
                )
        })
        .map(|(_, v)| v)
        .collect();
    let mut part_refs = Vec::with_capacity(1 + extra_parts.len());
    part_refs.push(doc_xml.as_str());
    for s in &extra_parts {
        part_refs.push(s.as_str());
    }
    let (doc_pr_id, _pic_id) = next_drawing_ids_across_parts(&part_refs);
    let requested_name = cli_opts
        .name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| image_path.file_stem().and_then(|s| s.to_str()))
        .unwrap_or("Figure");
    let fig_name = deduplicate_drawing_name(&part_refs, requested_name);
    let drawing_xml = if info.format == ImageFormat::Svg {
        build_svg_drawing_xml_with_wrap(
            None,
            &rid,
            cx_emu,
            cy_emu,
            u64::from(doc_pr_id),
            &fig_name,
            descr,
            wrap,
            h_align,
        )
    } else {
        build_drawing_xml(
            &rid,
            cx_emu,
            cy_emu,
            u64::from(doc_pr_id),
            &fig_name,
            descr,
            wrap,
            h_align,
        )
    };
    let (mut final_doc, inserted_para_idx) = insert_figure_paragraph_with_opts(
        &doc_xml,
        &drawing_xml,
        caption,
        after_para_idx,
        styles_xml.as_deref(),
        &insert_opts,
    )
    .map_err(|e| e.to_string())?;
    if caption.is_some_and(|c| !c.trim().is_empty())
        && (cli_opts.caption_bold.is_some() || cli_opts.caption_italic.is_some())
    {
        let idx_cap = DocumentIndex::parse(&final_doc).map_err(|e| e.to_string())?;
        let cap_spec = TextFormatSpec {
            bold: cli_opts.caption_bold,
            italic: cli_opts.caption_italic,
            ..Default::default()
        };
        let (styled_doc, _) = format_text(
            &final_doc,
            &idx_cap,
            &ParaScope::Single(ParaSelector::Index(inserted_para_idx + 1)),
            &cap_spec,
        )
        .map_err(|e| e.to_string())?;
        final_doc = styled_doc;
    }
    pkg.set_part_string("word/document.xml", &final_doc);

    let figs_now = list_figures(&final_doc, Some(&rels2)).map_err(|e| e.to_string())?;
    let new_fig_idx = figs_now
        .iter()
        .position(|f| f.para_index == inserted_para_idx)
        .unwrap_or_else(|| figs_now.len().saturating_sub(1));
    let is_floating = wrap != FigureWrapMode::Inline;

    Ok(FigureActionReport {
        action: "insert".to_string(),
        figure_index: new_fig_idx,
        para_index: inserted_para_idx,
        media_path,
        rid,
        cx_emu,
        cy_emu,
        is_floating,
        wrap_mode: wrap.as_str().to_string(),
        h_align: is_floating.then(|| h_align.as_wp_align().to_string()),
        dry_run: false,
        destination: None,
    })
}

pub fn parse_renumber_rule(
    shift_from: Option<usize>,
    shift_delta: Option<isize>,
    map_spec: Option<&str>,
) -> Result<RenumberRule, String> {
    if let Some(raw_map) = map_spec {
        let mut map = HashMap::new();
        for pair in raw_map.split(',') {
            let trimmed = pair.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (a, b) = trimmed
                .split_once("->")
                .or_else(|| trimmed.split_once(':'))
                .ok_or_else(|| {
                    format!("invalid map entry '{trimmed}' (expected OLD->NEW, e.g. 3->4,4->3)")
                })?;
            let old_n = a
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid figure number '{a}'"))?;
            let new_n = b
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid figure number '{b}'"))?;
            map.insert(old_n, new_n);
        }
        if map.is_empty() {
            return Err("renumber map cannot be empty".to_string());
        }
        Ok(RenumberRule::Map(map))
    } else if let (Some(from), Some(delta)) = (shift_from, shift_delta) {
        if delta == 0 {
            return Err("--delta must be non-zero".to_string());
        }
        Ok(RenumberRule::Shift { from, delta })
    } else {
        Err("must specify either (--from N --delta D) or (--map \"3->4,4->3\")".to_string())
    }
}

pub fn apply_figure_renumber(
    pkg: &mut DocxPackage,
    rule: &RenumberRule,
    track: bool,
    author: &str,
) -> Result<RenumberReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };
    let (updated, rep) = renumber_figures(&doc_xml, rule, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_replace(
    input: &Path,
    output: Option<&Path>,
    figure_idx: usize,
    image_path: &Path,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_figure_replace(&mut pkg, figure_idx, image_path, width_cm, height_cm)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    rep.dry_run = dry_run;
    rep.destination = save_rep
        .as_ref()
        .map(|r| r.destination.display().to_string());

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Replaced figure {} (p{}) with {} (rid={}, {:.2}x{:.2} cm)",
            rep.figure_index,
            rep.para_index,
            rep.media_path,
            rep.rid,
            rep.cx_emu as f64 / 360_000.0,
            rep.cy_emu as f64 / 360_000.0
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_insert_with_opts(
    input: &Path,
    output: Option<&Path>,
    image_path: &Path,
    para: Option<&str>,
    anchor: Option<&str>,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    caption: Option<&str>,
    descr: Option<&str>,
    wrap_raw: &str,
    h_align_raw: &str,
    name: Option<&str>,
    no_keep_with_caption: bool,
    caption_style: Option<&str>,
    caption_font: Option<&str>,
    caption_font_ea: Option<&str>,
    caption_size: Option<&str>,
    caption_bold: Option<bool>,
    caption_italic: Option<bool>,
    caption_align: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let wrap = FigureWrapMode::parse(wrap_raw).map_err(|e| e.to_string())?;
    let h_align = FigureHAlign::parse(h_align_raw).map_err(|e| e.to_string())?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let cli_opts = FigureInsertCliOptions {
        wrap,
        h_align,
        name,
        keep_with_caption: !no_keep_with_caption,
        caption_style,
        caption_font,
        caption_font_ea,
        caption_size,
        caption_bold,
        caption_italic,
        caption_align,
    };
    let mut rep = apply_figure_insert_extended(
        &mut pkg, image_path, para, anchor, width_cm, height_cm, caption, descr, &cli_opts,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    rep.dry_run = dry_run;
    rep.destination = save_rep
        .as_ref()
        .map(|r| r.destination.display().to_string());

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Inserted figure {} at p{} ({}, rid={}, {:.2}x{:.2} cm)",
            rep.figure_index,
            rep.para_index,
            rep.media_path,
            rep.rid,
            rep.cx_emu as f64 / 360_000.0,
            rep.cy_emu as f64 / 360_000.0
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CrossDocUpdateOutcome {
    pub file: String,
    pub dry_run: bool,
    pub report: CrossDocRenumberReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

pub(crate) fn slice_is_empty<T>(s: &&[T]) -> bool {
    s.is_empty()
}

#[derive(Debug, Serialize)]
struct WithCrossDocsReport<'a, T: Serialize> {
    #[serde(flatten)]
    primary: &'a T,
    #[serde(skip_serializing_if = "slice_is_empty")]
    cross_docs: &'a [CrossDocUpdateOutcome],
}

pub(crate) fn emit_cross_doc_write_json<T: Serialize>(
    rep: &T,
    cross_reports: &[CrossDocUpdateOutcome],
    dest: &Path,
    dry_run: bool,
    save_rep: Option<&SaveReport>,
) -> Result<(), String> {
    if cross_reports.is_empty() {
        emit_write_json(rep, dest, dry_run, save_rep)
    } else {
        emit_write_json(
            &WithCrossDocsReport {
                primary: rep,
                cross_docs: cross_reports,
            },
            dest,
            dry_run,
            save_rep,
        )
    }
}

pub(crate) fn print_dangling_and_cross_docs(
    dangling_refs: &[DanglingRef],
    cross_reports: &[CrossDocUpdateOutcome],
) {
    for d in dangling_refs {
        println!(
            "  [DANGLING] p{}: ref '{}' ({})",
            d.para_index, d.text, d.reason
        );
    }
    for cd in cross_reports {
        println!(
            "  [cross-doc] {}: {} replacement(s) across {} paragraph(s)",
            cd.file, cd.report.replacements, cd.report.paragraphs_modified
        );
    }
}

pub(crate) fn print_sync_details(
    label_mapping: &[(String, String)],
    number_mapping: &[(usize, usize)],
    dangling_refs: &[DanglingRef],
    cross_reports: &[CrossDocUpdateOutcome],
    paren_mapping: bool,
) {
    if !label_mapping.is_empty() {
        for (old_l, new_l) in label_mapping {
            if paren_mapping {
                println!("  mapping: ({old_l}) -> ({new_l})");
            } else {
                println!("  mapping: {old_l} -> {new_l}");
            }
        }
    } else {
        for (old_n, new_n) in number_mapping {
            if paren_mapping {
                println!("  mapping: ({old_n}) -> ({new_n})");
            } else {
                println!("  mapping: {old_n} -> {new_n}");
            }
        }
    }
    print_dangling_and_cross_docs(dangling_refs, cross_reports);
}

pub(crate) fn rule_to_old_new_pairs(rule: &RenumberRule, doc_xml: &str) -> Vec<(usize, usize)> {
    match rule {
        RenumberRule::Map(m) => {
            let mut pairs: Vec<(usize, usize)> = m
                .iter()
                .filter(|(o, n)| o != n)
                .map(|(&o, &n)| (o, n))
                .collect();
            pairs.sort_unstable();
            pairs
        }
        RenumberRule::Shift { from, .. } => {
            let mut max_n = 200usize;
            if let Ok(idx) = DocumentIndex::parse(doc_xml) {
                for p in &idx.paragraphs {
                    let mut cur = 0usize;
                    let mut in_digits = false;
                    for b in p.final_text.bytes() {
                        if b.is_ascii_digit() {
                            in_digits = true;
                            cur = cur.saturating_mul(10).saturating_add((b - b'0') as usize);
                        } else if in_digits {
                            max_n = max_n.max(cur.min(10_000));
                            cur = 0;
                            in_digits = false;
                        }
                    }
                    if in_digits {
                        max_n = max_n.max(cur.min(10_000));
                    }
                }
            }
            let mut pairs = Vec::new();
            for n in *from..=max_n {
                if let Some(new_n) = rule.apply_num(n) {
                    pairs.push((n, new_n));
                }
            }
            pairs
        }
    }
}

pub(crate) fn apply_cross_docs_renumber(
    cross_docs: &[PathBuf],
    label: &str,
    old_to_new: &[(usize, usize)],
    opts: &CrossDocRenumberOptions,
    commit: &CommitOptions,
) -> Result<Vec<CrossDocUpdateOutcome>, String> {
    let mut out = Vec::with_capacity(cross_docs.len());
    for sib_path in cross_docs {
        let mut sib_pkg = DocxPackage::open(sib_path).map_err(|e| e.to_string())?;
        let sib_xml = sib_pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let (updated, rep) = renumber_cross_doc_mentions(&sib_xml, label, old_to_new, opts)
            .map_err(|e| e.to_string())?;
        let changed = rep.replacements > 0 || rep.native_xrefs_updated > 0;
        let save_rep = if changed {
            sib_pkg.set_part_string("word/document.xml", &updated);
            commit_package(
                &mut sib_pkg,
                sib_path,
                sib_path,
                opts.track_changes,
                CommitOptions {
                    dry_run: commit.dry_run,
                    word_sync: commit.word_sync,
                    session_backup: commit.session_backup,
                    expected_sha256: None,
                    diff: commit.diff,
                },
            )?
        } else {
            None
        };
        out.push(CrossDocUpdateOutcome {
            file: redact_home_path(&sib_path.display().to_string()),
            dry_run: commit.dry_run,
            report: rep,
            destination: save_rep.map(|r| redact_home_path(&r.destination.display().to_string())),
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_renumber(
    input: &Path,
    output: Option<&Path>,
    from: Option<usize>,
    delta: Option<isize>,
    map_spec: Option<&str>,
    cross_docs: &[PathBuf],
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let rule = parse_renumber_rule(from, delta, map_spec)?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let pre_doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let pairs = rule_to_old_new_pairs(&rule, &pre_doc_xml);
    let rep = apply_figure_renumber(&mut pkg, &rule, track, author)?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit.clone())?;
    let cross_reports = if cross_docs.is_empty() {
        Vec::new()
    } else {
        apply_cross_docs_renumber(
            cross_docs,
            "figure",
            &pairs,
            &CrossDocRenumberOptions {
                track_changes: track,
                author: author.to_string(),
                ..Default::default()
            },
            &commit,
        )?
    };

    if json_out {
        emit_cross_doc_write_json(
            &rep,
            &cross_reports,
            dest,
            commit.dry_run,
            save_rep.as_ref(),
        )?;
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Renumbered {} figure reference(s) across {} paragraph(s)",
            rep.replacements, rep.paragraphs_modified
        );
        for c in &rep.changes {
            println!(
                "  p{}: '{}' -> '{}'",
                c.para_index,
                escape_terminal_text(&c.before),
                escape_terminal_text(&c.after)
            );
        }
        print_dangling_and_cross_docs(&[], &cross_reports);
    }
    Ok(())
}

pub fn enable_update_fields_in_settings(pkg: &mut DocxPackage) -> Result<(), String> {
    if pkg.has_part("word/settings.xml") {
        let settings_xml = pkg
            .read_part_string("word/settings.xml")
            .map_err(|e| e.to_string())?;
        if let Some(updated) = ensure_update_fields(&settings_xml).map_err(|e| e.to_string())? {
            pkg.set_part_string("word/settings.xml", &updated);
        }
    } else {
        pkg.set_part_string(
            "word/settings.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:updateFields w:val="true"/>"#,
                r#"</w:settings>"#,
            ),
        );
        crate::doc_cmds::ensure_settings_part_registered(pkg)?;
    }
    Ok(())
}

pub fn parse_label_list(spec: Option<&str>) -> Vec<String> {
    let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    raw.split(',')
        .map(|item| item.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn build_xref_opts(
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
) -> Result<XrefOptions, String> {
    let mode = match numbering {
        Some(n) => NumberingMode::parse(n).map_err(|e| e.to_string())?,
        None => NumberingMode::Auto,
    };
    Ok(XrefOptions {
        numbering: mode,
        chapter: chapter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        custom_label: custom_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
}

#[derive(Debug, Clone, Copy)]
pub struct XrefReorderOptions<'a> {
    pub scope: &'a str,
    pub order_spec: Option<&'a str>,
    pub delete_spec: Option<&'a str>,
    pub numbering: Option<&'a str>,
    pub chapter: Option<&'a str>,
    pub custom_label: Option<&'a str>,
    pub track: bool,
    pub author: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct XrefSyncCmdOptions<'a> {
    pub output: Option<&'a Path>,
    pub scope: &'a str,
    pub numbering: Option<&'a str>,
    pub chapter: Option<&'a str>,
    pub custom_label: Option<&'a str>,
    pub cross_docs: &'a [PathBuf],
    pub track: bool,
    pub author: &'a str,
    pub json_out: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct XrefReorderCmdOptions<'a> {
    pub sync: XrefSyncCmdOptions<'a>,
    pub order_spec: Option<&'a str>,
    pub delete_spec: Option<&'a str>,
}

impl<'a> XrefReorderCmdOptions<'a> {
    fn reorder_options(&self) -> XrefReorderOptions<'a> {
        XrefReorderOptions {
            scope: self.sync.scope,
            order_spec: self.order_spec,
            delete_spec: self.delete_spec,
            numbering: self.sync.numbering,
            chapter: self.sync.chapter,
            custom_label: self.sync.custom_label,
            track: self.sync.track,
            author: self.sync.author,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct XrefLinkCmdOptions<'a> {
    pub output: Option<&'a Path>,
    pub scope: &'a str,
    pub numbering: Option<&'a str>,
    pub custom_label: Option<&'a str>,
    pub json_out: bool,
}

pub(crate) fn xref_edit_options(track: bool, author: &str) -> EditOptions {
    EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    }
}

pub(crate) fn mutate_document_xml<R, E, F>(pkg: &mut DocxPackage, mutate: F) -> Result<R, String>
where
    E: std::fmt::Display,
    F: FnOnce(&str) -> Result<(String, R), E>,
{
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = mutate(&doc_xml).map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }
    Ok(rep)
}

pub(crate) fn run_package_cmd<R, F, P>(
    input: &Path,
    output: Option<&Path>,
    track: bool,
    commit: CommitOptions,
    json_out: bool,
    apply: F,
    print_text: P,
) -> Result<(), String>
where
    R: Serialize,
    F: FnOnce(&mut DocxPackage) -> Result<R, String>,
    P: FnOnce(&str, &R),
{
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply(&mut pkg)?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        print_text(prefix, &rep);
    }
    Ok(())
}

pub(crate) trait XrefEntity {
    type Scope;
    type SyncReport: Serialize;
    type ReorderReport: Serialize;
    type LinkReport: Serialize;

    const CROSS_DOC_LABEL: &'static str;

    fn parse_scope(scope: &str) -> Result<Self::Scope, String>;
    fn set_cross_doc_scope(opts: &mut CrossDocRenumberOptions, scope: Self::Scope);

    fn sync_xml(
        doc_xml: &str,
        scope: Self::Scope,
        edit_opts: &EditOptions,
        xref_opts: &XrefOptions,
    ) -> Result<(String, Self::SyncReport), String>;

    fn reorder_xml(
        doc_xml: &str,
        scope: Self::Scope,
        new_order: Option<&[String]>,
        delete: &[String],
        edit_opts: &EditOptions,
        xref_opts: &XrefOptions,
    ) -> Result<(String, Self::ReorderReport), String>;

    fn link_xml(
        doc_xml: &str,
        scope: Self::Scope,
        xref_opts: &XrefOptions,
    ) -> Result<(String, Self::LinkReport), String>;

    fn sync_cross_doc_info(rep: &Self::SyncReport) -> (&[(usize, usize)], &[usize]);
    fn reorder_cross_doc_info(rep: &Self::ReorderReport) -> (&[(usize, usize)], &[usize]);

    fn print_sync_report(
        prefix: &str,
        rep: &Self::SyncReport,
        cross_reports: &[CrossDocUpdateOutcome],
    );

    fn print_reorder_report(
        prefix: &str,
        rep: &Self::ReorderReport,
        cross_reports: &[CrossDocUpdateOutcome],
    );

    fn print_link_report(prefix: &str, rep: &Self::LinkReport);
}

fn run_cross_doc_cmd<E, R, F, X, P>(
    input: &Path,
    opts: &XrefSyncCmdOptions<'_>,
    commit: CommitOptions,
    apply: F,
    cross_doc_info: X,
    print_text: P,
) -> Result<(), String>
where
    E: XrefEntity,
    R: Serialize,
    F: FnOnce(&mut DocxPackage) -> Result<R, String>,
    X: FnOnce(&R) -> (&[(usize, usize)], &[usize]),
    P: FnOnce(&str, &R, &[CrossDocUpdateOutcome]),
{
    let dest = opts.output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply(&mut pkg)?;
    let save_rep = commit_package(&mut pkg, input, dest, opts.track, commit.clone())?;
    let cross_reports = if opts.cross_docs.is_empty() {
        Vec::new()
    } else {
        let parsed_scope = E::parse_scope(opts.scope)?;
        let xref_opts = build_xref_opts(opts.numbering, opts.chapter, opts.custom_label)?;
        let (number_mapping, deleted_numbers) = cross_doc_info(&rep);
        let mut cross_opts = CrossDocRenumberOptions {
            deleted_numbers: deleted_numbers.to_vec(),
            numbering: xref_opts.numbering,
            chapter: xref_opts.chapter,
            custom_label: xref_opts.custom_label,
            track_changes: opts.track,
            author: opts.author.to_string(),
            ..Default::default()
        };
        E::set_cross_doc_scope(&mut cross_opts, parsed_scope);
        apply_cross_docs_renumber(
            opts.cross_docs,
            E::CROSS_DOC_LABEL,
            number_mapping,
            &cross_opts,
            &commit,
        )?
    };

    if opts.json_out {
        emit_cross_doc_write_json(
            &rep,
            &cross_reports,
            dest,
            commit.dry_run,
            save_rep.as_ref(),
        )?;
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        print_text(prefix, &rep, &cross_reports);
    }
    Ok(())
}

pub(crate) fn apply_entity_xref_sync<E: XrefEntity>(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
) -> Result<E::SyncReport, String> {
    let parsed_scope = E::parse_scope(scope)?;
    let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
    let opts = xref_edit_options(track, author);
    mutate_document_xml(pkg, |doc_xml| {
        E::sync_xml(doc_xml, parsed_scope, &opts, &xref_opts)
    })
}

pub(crate) fn cmd_entity_xref_sync<E: XrefEntity>(
    input: &Path,
    opts: &XrefSyncCmdOptions<'_>,
    commit: CommitOptions,
) -> Result<(), String> {
    run_cross_doc_cmd::<E, _, _, _, _>(
        input,
        opts,
        commit,
        |pkg| {
            apply_entity_xref_sync::<E>(
                pkg,
                opts.scope,
                opts.numbering,
                opts.chapter,
                opts.custom_label,
                opts.track,
                opts.author,
            )
        },
        E::sync_cross_doc_info,
        E::print_sync_report,
    )
}

pub(crate) fn apply_entity_xref_reorder<E: XrefEntity>(
    pkg: &mut DocxPackage,
    opts: &XrefReorderOptions<'_>,
) -> Result<E::ReorderReport, String> {
    let parsed_scope = E::parse_scope(opts.scope)?;
    let order_vec = parse_label_list(opts.order_spec);
    let delete_vec = parse_label_list(opts.delete_spec);
    if order_vec.is_empty() && delete_vec.is_empty() {
        return Err(
            "specify at least one of --order <comma-list> or --delete <comma-list>".to_string(),
        );
    }
    let xref_opts = build_xref_opts(opts.numbering, opts.chapter, opts.custom_label)?;
    let new_order = (!order_vec.is_empty()).then_some(order_vec.as_slice());
    let edit_opts = xref_edit_options(opts.track, opts.author);
    mutate_document_xml(pkg, |doc_xml| {
        E::reorder_xml(
            doc_xml,
            parsed_scope,
            new_order,
            &delete_vec,
            &edit_opts,
            &xref_opts,
        )
    })
}

pub(crate) fn cmd_entity_xref_reorder<E: XrefEntity>(
    input: &Path,
    opts: &XrefReorderCmdOptions<'_>,
    commit: CommitOptions,
) -> Result<(), String> {
    let reorder_opts = opts.reorder_options();
    run_cross_doc_cmd::<E, _, _, _, _>(
        input,
        &opts.sync,
        commit,
        |pkg| apply_entity_xref_reorder::<E>(pkg, &reorder_opts),
        E::reorder_cross_doc_info,
        E::print_reorder_report,
    )
}

pub(crate) fn apply_entity_xref_link<E: XrefEntity>(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    custom_label: Option<&str>,
) -> Result<E::LinkReport, String> {
    let parsed_scope = E::parse_scope(scope)?;
    let xref_opts = build_xref_opts(numbering, None, custom_label)?;
    mutate_document_xml(pkg, |doc_xml| {
        E::link_xml(doc_xml, parsed_scope, &xref_opts)
    })
}

pub(crate) fn cmd_entity_xref_link<E: XrefEntity>(
    input: &Path,
    opts: &XrefLinkCmdOptions<'_>,
    commit: CommitOptions,
) -> Result<(), String> {
    run_package_cmd(
        input,
        opts.output,
        false,
        commit,
        opts.json_out,
        |pkg| apply_entity_xref_link::<E>(pkg, opts.scope, opts.numbering, opts.custom_label),
        E::print_link_report,
    )
}

struct FigureXrefEntity;

impl XrefEntity for FigureXrefEntity {
    type Scope = FigureScope;
    type SyncReport = FigureSyncReport;
    type ReorderReport = FigureReorderReport;
    type LinkReport = LinkXrefReport;

    const CROSS_DOC_LABEL: &'static str = "figure";

    fn parse_scope(scope: &str) -> Result<Self::Scope, String> {
        FigureScope::parse(scope).map_err(|e| e.to_string())
    }

    fn set_cross_doc_scope(opts: &mut CrossDocRenumberOptions, scope: Self::Scope) {
        opts.figure_scope = Some(scope);
    }

    fn sync_xml(
        doc_xml: &str,
        scope: Self::Scope,
        edit_opts: &EditOptions,
        xref_opts: &XrefOptions,
    ) -> Result<(String, Self::SyncReport), String> {
        sync_figures_auto_with_opts(doc_xml, scope, edit_opts, xref_opts).map_err(|e| e.to_string())
    }

    fn reorder_xml(
        doc_xml: &str,
        scope: Self::Scope,
        new_order: Option<&[String]>,
        delete: &[String],
        edit_opts: &EditOptions,
        xref_opts: &XrefOptions,
    ) -> Result<(String, Self::ReorderReport), String> {
        reorder_figures_by_label(doc_xml, scope, new_order, delete, edit_opts, xref_opts)
            .map_err(|e| e.to_string())
    }

    fn link_xml(
        doc_xml: &str,
        scope: Self::Scope,
        xref_opts: &XrefOptions,
    ) -> Result<(String, Self::LinkReport), String> {
        link_figure_xrefs_with_opts(doc_xml, scope, xref_opts).map_err(|e| e.to_string())
    }

    fn sync_cross_doc_info(rep: &Self::SyncReport) -> (&[(usize, usize)], &[usize]) {
        (&rep.number_mapping, &[])
    }

    fn reorder_cross_doc_info(rep: &Self::ReorderReport) -> (&[(usize, usize)], &[usize]) {
        (&rep.sync.number_mapping, &rep.deleted)
    }

    fn print_sync_report(
        prefix: &str,
        rep: &Self::SyncReport,
        cross_reports: &[CrossDocUpdateOutcome],
    ) {
        println!(
            "{prefix} Synced {:?} scope ({}): {} figure(s), {} replacement(s) across {} paragraph(s), {} native xref(s), {} dangling ref(s)",
            rep.scope,
            rep.numbering_mode,
            rep.figures_detected,
            rep.replacements,
            rep.paragraphs_modified,
            rep.native_xrefs_updated,
            rep.dangling_refs.len()
        );
        print_sync_details(
            &rep.label_mapping,
            &rep.number_mapping,
            &rep.dangling_refs,
            cross_reports,
            false,
        );
    }

    fn print_reorder_report(
        prefix: &str,
        rep: &Self::ReorderReport,
        cross_reports: &[CrossDocUpdateOutcome],
    ) {
        println!(
            "{prefix} Reordered figures ({}, deleted={:?}, remaining={}, sync replacements={})",
            rep.sync.numbering_mode,
            rep.deleted_labels,
            rep.sync.figures_detected,
            rep.sync.replacements
        );
        print_dangling_and_cross_docs(&rep.sync.dangling_refs, cross_reports);
    }

    fn print_link_report(prefix: &str, rep: &Self::LinkReport) {
        println!(
            "{prefix} Linked {} caption SEQ field(s) and {} prose REF field(s) (quiet-open)",
            rep.captions_linked, rep.prose_refs_linked
        );
    }
}

pub fn apply_figure_sync(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
) -> Result<FigureSyncReport, String> {
    apply_entity_xref_sync::<FigureXrefEntity>(
        pkg,
        scope,
        numbering,
        chapter,
        custom_label,
        track,
        author,
    )
}

pub fn cmd_figure_sync(
    input: &Path,
    opts: &XrefSyncCmdOptions<'_>,
    commit: CommitOptions,
) -> Result<(), String> {
    cmd_entity_xref_sync::<FigureXrefEntity>(input, opts, commit)
}

pub fn apply_figure_reorder(
    pkg: &mut DocxPackage,
    opts: &XrefReorderOptions<'_>,
) -> Result<FigureReorderReport, String> {
    apply_entity_xref_reorder::<FigureXrefEntity>(pkg, opts)
}

pub fn cmd_figure_reorder(
    input: &Path,
    opts: &XrefReorderCmdOptions<'_>,
    commit: CommitOptions,
) -> Result<(), String> {
    cmd_entity_xref_reorder::<FigureXrefEntity>(input, opts, commit)
}

pub fn apply_figure_link(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    custom_label: Option<&str>,
) -> Result<LinkXrefReport, String> {
    apply_entity_xref_link::<FigureXrefEntity>(pkg, scope, numbering, custom_label)
}

pub fn cmd_figure_link(
    input: &Path,
    opts: &XrefLinkCmdOptions<'_>,
    commit: CommitOptions,
) -> Result<(), String> {
    cmd_entity_xref_link::<FigureXrefEntity>(input, opts, commit)
}

pub fn cmd_xref_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let entries = list_xrefs(&idx);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?
        );
    } else if entries.is_empty() {
        println!("No native Word SEQ/REF cross-reference fields found.");
    } else {
        println!("Found {} native cross-reference field(s):", entries.len());
        for e in entries {
            let p_str = e
                .para_index
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let broken_tag = if e.broken { " [BROKEN]" } else { "" };
            println!(
                "  [{p_str} | {} | target={}{} ] display='{}'",
                e.kind,
                escape_terminal_text(&e.target),
                broken_tag,
                escape_terminal_text(&e.display_text)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn apply_xref_sync(pkg: &mut DocxPackage) -> Result<XrefSyncReport, String> {
    apply_xref_sync_with_opts(pkg, false).map(|(xref, _)| xref)
}

pub fn apply_xref_sync_with_opts(
    pkg: &mut DocxPackage,
    update_fields_on_open: bool,
) -> Result<(XrefSyncReport, TocSyncReport), String> {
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
    let (after_xref, xref_rep) = sync_native_xrefs(&doc_xml).map_err(|e| e.to_string())?;
    let (after_toc, toc_rep) =
        sync_toc_fields(&after_xref, styles_xml.as_deref()).map_err(|e| e.to_string())?;
    if after_toc != doc_xml {
        pkg.set_part_string("word/document.xml", &after_toc);
    }
    if update_fields_on_open {
        enable_update_fields_in_settings(pkg)?;
    }
    Ok((xref_rep, toc_rep))
}

pub fn cmd_xref_sync(
    input: &Path,
    output: Option<&Path>,
    update_fields_on_open: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let (rep, toc) = apply_xref_sync_with_opts(&mut pkg, update_fields_on_open)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;

    if json_out {
        #[derive(Serialize)]
        struct XrefSyncCliReport {
            #[serde(flatten)]
            xref: XrefSyncReport,
            toc: TocSyncReport,
            update_fields_enabled: bool,
        }
        let out = XrefSyncCliReport {
            xref: rep,
            toc,
            update_fields_enabled: update_fields_on_open,
        };
        emit_write_json(&out, dest, commit.dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let open_mode = if update_fields_on_open {
            "updateFields=true"
        } else {
            "quiet-open"
        };
        println!(
            "{prefix} Updated {} SEQ field(s), {} REF field(s), {} PAGEREF field(s), {} TOC field(s) ({} broken ref(s), {open_mode})",
            rep.seq_updated,
            rep.ref_updated,
            rep.pageref_updated,
            toc.toc_fields_updated,
            rep.broken_refs.len()
        );
        for d in &rep.broken_refs {
            println!(
                "  [BROKEN] p{}: '{}' ({})",
                d.para_index,
                escape_terminal_text(&d.text),
                escape_terminal_text(&d.reason)
            );
        }
    }
    Ok(())
}

fn scan_source_dir_candidates(source_dir: &Path) -> Result<Vec<SourceMediaCandidate>, String> {
    if !source_dir.exists() {
        return Err(format!(
            "source directory '{}' does not exist",
            redact_home_path(&source_dir.display().to_string())
        ));
    }
    if !source_dir.is_dir() {
        return Err(format!(
            "source path '{}' is not a directory",
            redact_home_path(&source_dir.display().to_string())
        ));
    }

    let mut out = Vec::new();
    let mut dirs_to_scan = vec![(source_dir.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = dirs_to_scan.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| {
            format!(
                "failed reading source directory '{}': {e}",
                redact_home_path(&dir.display().to_string())
            )
        })?;
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() && depth == 0 {
                let is_hidden = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with('.'));
                if !is_hidden {
                    dirs_to_scan.push((path, depth + 1));
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "svg" | "webp") {
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let sha256 = sha256_file_hex(&path).map_err(|e| {
                format!(
                    "failed hashing source image '{}': {e}",
                    redact_home_path(&path.display().to_string())
                )
            })?;
            out.push(SourceMediaCandidate {
                redacted_path: redact_home_path(&path.display().to_string()),
                file_name,
                stem,
                ext,
                sha256,
            });
        }
    }
    out.sort_by(|a, b| a.redacted_path.cmp(&b.redacted_path));
    Ok(out)
}

pub fn apply_figure_props(
    pkg: &mut DocxPackage,
    selector: &FigureSelector,
    spec: &FigurePropsUpdate,
) -> Result<FigurePropsReport, String> {
    let mut batch = pkg
        .read_parts_batch_strings(&["word/document.xml", "word/_rels/document.xml.rels"])
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .remove("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let rels_xml = batch.remove("word/_rels/document.xml.rels");
    let (updated_doc, rep) = patch_figure_properties(&doc_xml, rels_xml.as_deref(), selector, spec)
        .map_err(|e| e.to_string())?;
    if rep.modified {
        pkg.set_part_string("word/document.xml", &updated_doc);
    }
    Ok(rep)
}

pub fn apply_figure_fix_overflow(pkg: &mut DocxPackage) -> Result<FigureOverflowFixReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated_doc, rep) = fix_figure_margin_overflows(&doc_xml).map_err(|e| e.to_string())?;
    if rep.modified {
        pkg.set_part_string("word/document.xml", &updated_doc);
    }
    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct FigurePropsCliReport {
    #[serde(flatten)]
    pub report: FigurePropsReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_props(
    input: &Path,
    output: Option<&Path>,
    index: Option<usize>,
    rid: Option<&str>,
    caption: Option<&str>,
    descr: Option<&str>,
    title: Option<&str>,
    width_cm: Option<f64>,
    width_pt: Option<f64>,
    width_in: Option<f64>,
    height_cm: Option<f64>,
    scale: Option<f64>,
    allow_overflow: bool,
    wrap: Option<&str>,
    align: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let selector = FigureSelector::from_args(index, rid, caption).map_err(|e| e.to_string())?;
    let parsed_wrap = wrap
        .map(FigureWrapMode::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let parsed_align = align
        .map(FigureHAlign::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let spec = FigurePropsUpdate {
        descr: descr.map(str::to_string),
        title: title.map(str::to_string),
        width_cm,
        width_pt,
        width_in,
        height_cm,
        scale,
        allow_overflow,
        wrap: parsed_wrap,
        h_align: parsed_align,
    };

    let dest = output.unwrap_or(input);
    let has_if_match = commit.expected_sha256.is_some();
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_figure_props(&mut pkg, &selector, &spec)?;

    let save_rep = if rep.modified || output.is_some() || has_if_match {
        commit_package(&mut pkg, input, dest, false, commit)?
    } else {
        None
    };

    let out = FigurePropsCliReport {
        report: rep,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else if !out.report.modified && out.destination.is_none() {
        println!(
            "[OK] Figure {} (p{}) already matches requested properties (zero-touch).",
            out.report.figure_index, out.report.para_index
        );
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = out
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        println!(
            "{prefix} Updated figure {} (p{}) props (descr={}, title={}, resized={}, clamped={}, wrap={}, align={}){tail}",
            out.report.figure_index,
            out.report.para_index,
            out.report.descr_updated,
            out.report.title_updated,
            out.report.resized,
            out.report.clamped_to_margin,
            out.report.wrap_updated,
            out.report.align_updated
        );
    }
    Ok(())
}

#[cfg(test)]
pub fn apply_figure_audit(
    pkg: &DocxPackage,
    source_dir: Option<&Path>,
    min_dpi: f64,
    require_opaque: bool,
) -> Result<FigureAuditReport, String> {
    let ext = FigureAuditExtendedOptions::from(&wordx_review::FigureAuditOptions {
        min_dpi,
        require_opaque,
    });
    apply_figure_audit_with_opts(pkg, source_dir, &ext)
}

pub fn apply_figure_audit_with_opts(
    pkg: &DocxPackage,
    source_dir: Option<&Path>,
    opts: &FigureAuditExtendedOptions,
) -> Result<FigureAuditReport, String> {
    if !opts.min_dpi.is_finite() || opts.min_dpi <= 0.0 {
        return Err("--min-dpi must be a positive finite number".to_string());
    }
    let mut batch = pkg
        .read_parts_batch_strings(&["word/document.xml", "word/_rels/document.xml.rels"])
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .remove("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let rels_xml = batch.remove("word/_rels/document.xml.rels");

    let figs = list_figures(&doc_xml, rels_xml.as_deref()).map_err(|e| e.to_string())?;
    let unique_targets: BTreeSet<String> = figs
        .iter()
        .filter_map(|f| f.media_target.as_deref())
        .filter_map(|t| validate_part_name(t).ok())
        .collect();
    let target_refs: Vec<&str> = unique_targets.iter().map(String::as_str).collect();
    let media_map: BTreeMap<String, Vec<u8>> = if target_refs.is_empty() {
        BTreeMap::new()
    } else {
        pkg.read_parts_batch(&target_refs)
            .map_err(|e| e.to_string())?
    };

    let (source_dir_redacted, candidates) = match source_dir {
        Some(dir) => (
            Some(redact_home_path(&dir.display().to_string())),
            Some(scan_source_dir_candidates(dir)?),
        ),
        None => (None, None),
    };

    audit_figures_with_opts(
        &doc_xml,
        rels_xml.as_deref(),
        source_dir_redacted,
        candidates.as_deref(),
        opts,
        |part| {
            validate_part_name(part)
                .ok()
                .and_then(|norm| media_map.get(&norm).map(Vec::as_slice))
        },
        sha256_hex,
    )
    .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_audit_with_opts(
    path: &Path,
    output: Option<&Path>,
    source_dir: Option<&Path>,
    min_dpi: f64,
    require_opaque: bool,
    fix_overflow: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let mut pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let ext_opts = FigureAuditExtendedOptions {
        min_dpi,
        require_opaque,
        require_alt_text: true,
        check_margin_overflow: true,
    };

    let fix_meta = if fix_overflow {
        let dest = output.unwrap_or(path);
        let has_if_match = commit.expected_sha256.is_some();
        let dry_run = commit.dry_run;
        let fix_rep = apply_figure_fix_overflow(&mut pkg)?;
        let save_rep = if fix_rep.modified || output.is_some() || has_if_match {
            commit_package(&mut pkg, path, dest, false, commit)?
        } else {
            None
        };
        let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
        Some((
            fix_rep,
            dry_run,
            save_rep.map(|r| r.destination.display().to_string()),
            hashes,
        ))
    } else {
        None
    };

    let rep = apply_figure_audit_with_opts(&pkg, source_dir, &ext_opts)?;

    if json_out {
        if let Some((overflow_fix, dry_run, destination, hashes)) = fix_meta {
            #[derive(Serialize)]
            struct FigureAuditFixCliReport {
                #[serde(flatten)]
                audit: FigureAuditReport,
                overflow_fix: FigureOverflowFixReport,
                dry_run: bool,
                destination: Option<String>,
            }
            let out = FigureAuditFixCliReport {
                audit: rep,
                overflow_fix,
                dry_run,
                destination,
            };
            emit_write_json_with_hashes(&out, &hashes)?;
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        }
    } else {
        if let Some((ref fix_rep, dry_run, ref destination, _)) = fix_meta {
            let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
            let tail = destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default();
            println!(
                "{prefix} Fixed {} overflowing figure(s){tail}",
                fix_rep.fixed_count
            );
        }
        println!(
            "Figure Audit ({} figures, min_dpi={:.0}, require_opaque={}, stale={}, low_dpi={}, alpha={}, distorted={}, missing_alt={}, overflow={}, issues={}):",
            rep.total_figures,
            rep.min_dpi,
            rep.require_opaque,
            rep.stale_count,
            rep.low_dpi_count,
            rep.alpha_count,
            rep.distortion_count,
            rep.missing_alt_text_count,
            rep.margin_overflow_count,
            rep.total_issues
        );
        for f in &rep.figures {
            let dpi_str = match (f.dpi_x, f.dpi_y) {
                (Some(dx), Some(dy)) => format!("{dx:.1}x{dy:.1} DPI"),
                _ if f.is_vector => "vector".to_string(),
                _ => "n/a".to_string(),
            };
            let width_str = match (f.actual_width_cm, f.printable_width_cm) {
                (Some(aw), Some(pw)) => format!(" | width={aw:.2}/{pw:.2} cm"),
                _ => String::new(),
            };
            println!(
                "  [fig {} | p{}] {} | {}{} | alpha={} | status={:?} | issues={}",
                f.index,
                f.para_index,
                escape_terminal_text(f.media_target.as_deref().unwrap_or("-")),
                dpi_str,
                width_str,
                f.has_alpha,
                f.source_status,
                f.issues.len()
            );
            for iss in &f.issues {
                println!(
                    "    [{}] {}",
                    escape_terminal_text(&iss.code),
                    escape_terminal_text(&iss.message)
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_floating_anchor_and_replace_preserving_anchor_in_landscape_section() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_figure_anchor_test");
        let dir = _dir_guard.path();

        // 1200x600 PNG header (96 DPI -> natural width 12.5" = 11,430,000 EMUs)
        let mut png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&1200u32.to_be_bytes());
        png_bytes.extend_from_slice(&600u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0]);
        let png_path = dir.join("wide.png");
        std::fs::write(&png_path, &png_bytes).unwrap();

        let svg_path = dir.join("wide.svg");
        std::fs::write(
            &svg_path,
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 500"><rect width="1000" height="500"/></svg>"#,
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:pPr><w:r><w:t>Portrait</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Landscape</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );

        let ins = apply_figure_insert_with_opts(
            &mut pkg,
            &png_path,
            Some("p1"),
            None,
            None,
            None,
            Some("Figure 1 | Wide landscape panel."),
            Some("Wide diagram"),
            FigureWrapMode::Square,
            FigureHAlign::Right,
        )
        .unwrap();
        assert!(ins.is_floating);
        assert_eq!(ins.wrap_mode, "square");
        assert_eq!(ins.h_align.as_deref(), Some("right"));
        assert_eq!(ins.cx_emu, (16838 - 2880) * 635); // 8,863,330 EMUs (> 5.94M portrait cap!)

        let doc_after_ins = pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_after_ins.contains("<wp:anchor "));
        assert!(doc_after_ins.contains(r#"<wp:wrapSquare wrapText="bothSides"/>"#));
        assert!(doc_after_ins.contains(r#"<wp:align>right</wp:align>"#));

        // Replace PNG anchor with SVG -> must preserve <wp:anchor>, wrapSquare, align right!
        let rep = apply_figure_replace(&mut pkg, 0, &svg_path, None, None).unwrap();
        assert!(rep.is_floating);
        let doc_after_rep = pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_after_rep.contains("<wp:anchor "));
        assert!(doc_after_rep.contains(r#"<wp:wrapSquare wrapText="bothSides"/>"#));
        assert!(doc_after_rep.contains(r#"<wp:align>right</wp:align>"#));
        assert!(doc_after_rep.contains("<asvg:svgBlip"));
    }

    #[test]
    fn apply_figure_audit_matches_per_part_reads_with_single_batch_zip_access() {
        use wordx_pkg::SaveOptions;
        use wordx_review::{
            FigureAuditExtendedOptions, FigureAuditOptions, FigureSourceStatus,
            audit_figures_with_opts,
        };

        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_figure_audit_batch_test");
        let dir = _dir_guard.path();
        let src_dir = dir.join("sources");
        std::fs::create_dir_all(&src_dir).unwrap();

        // 1) PNG RGBA (color_type=6) 600x300 at 3x1 in -> low DPI + aspect distortion + alpha
        let mut png_rgba = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_rgba.extend_from_slice(&600u32.to_be_bytes());
        png_rgba.extend_from_slice(&300u32.to_be_bytes());
        png_rgba.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);

        // 2) JPEG SOF0 1200x600 at 2x1 in -> 600 DPI, opaque, 0% distortion
        let jpg_sof0: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x02, 0x58, 0x04, 0xB0, 0x03, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];

        // 3) SVG vector
        let svg_bytes =
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"/>"#.to_vec();

        // Disk sources: fig1.png differs (stale), photo.jpg matches (fresh)
        let mut stale_png = png_rgba.clone();
        stale_png.push(0xAA);
        std::fs::write(src_dir.join("fig1.png"), &stale_png).unwrap();
        std::fs::write(src_dir.join("photo.jpg"), &jpg_sof0).unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut mem_pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        mem_pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Default Extension="jpg" ContentType="image/jpeg"/><Default Extension="svg" ContentType="image/svg+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        mem_pkg.set_part_string(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fig1.png"/>"#,
                r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/photo.jpg"/>"#,
                r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/plot.svg"/>"#,
                r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/missing.png"/>"#,
                r#"</Relationships>"#,
            ),
        );
        // Includes duplicate reference to rId1 (media/fig1.png) and missing target rId4
        mem_pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="2743200" cy="914400"/><wp:docPr id="1" name="Figure 1"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="1828800" cy="914400"/><wp:docPr id="2" name="Figure 2"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="457200"/><wp:docPr id="3" name="Figure 3"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId3"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="2743200" cy="914400"/><wp:docPr id="4" name="Figure 4"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="914400"/><wp:docPr id="5" name="Figure 5"/><a:graphic><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId4"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        mem_pkg.set_part_bytes("word/media/fig1.png", png_rgba);
        mem_pkg.set_part_bytes("word/media/photo.jpg", jpg_sof0);
        mem_pkg.set_part_bytes("word/media/plot.svg", svg_bytes);

        let docx_path = dir.join("audit_batch.docx");
        mem_pkg
            .save_atomic(&docx_path, SaveOptions::default())
            .unwrap();

        let pkg = DocxPackage::open(&docx_path).unwrap();
        let batch_report = apply_figure_audit(&pkg, Some(&src_dir), 300.0, true).unwrap();

        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels").ok();
        let candidates = scan_source_dir_candidates(&src_dir).unwrap();
        let per_part_report = audit_figures_with_opts(
            &doc_xml,
            rels_xml.as_deref(),
            Some(redact_home_path(&src_dir.display().to_string())),
            Some(&candidates),
            &FigureAuditExtendedOptions::from(&FigureAuditOptions {
                min_dpi: 300.0,
                require_opaque: true,
            }),
            |part| pkg.read_part_bytes(part).ok(),
            sha256_hex,
        )
        .unwrap();

        assert_eq!(batch_report, per_part_report);
        assert_eq!(batch_report.total_figures, 5);
        assert_eq!(batch_report.stale_count, 2);
        assert_eq!(batch_report.low_dpi_count, 2);
        assert_eq!(batch_report.alpha_count, 2);
        assert_eq!(batch_report.distortion_count, 2);
        assert_eq!(
            batch_report.figures[1].source_status,
            FigureSourceStatus::Fresh
        );
        assert_eq!(
            batch_report.figures[2].source_status,
            FigureSourceStatus::Unmatched
        );
        assert!(
            batch_report.figures[4]
                .issues
                .iter()
                .any(|i| i.code == "FIG_MISSING_MEDIA")
        );
    }

    #[test]
    fn figure_props_zero_touch_and_audit_alt_text_overflow_fix_roundtrip() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_figure_props_audit_test");
        let dir = _dir_guard.path();
        let doc_path = dir.join("fig_props.docx");
        crate::commands::apply_new(&doc_path, "blank", "a4", None, None, true).unwrap();

        // 20 cm = 7,200,000 EMU (> A4 printable width ~15.92 cm = 5,730,875 EMU), missing descr
        let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_bytes.extend_from_slice(&1200u32.to_be_bytes());
        png_bytes.extend_from_slice(&600u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_bytes("word/media/image1.png", png_bytes);
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Default Extension="png" ContentType="image/png"/></Types>"#,
            ),
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            &rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rId10" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="7200000" cy="3600000"/><wp:docPr id="1" name="Figure 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId10"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let disk_pkg = DocxPackage::open(&doc_path).unwrap();
        let audit1 =
            apply_figure_audit_with_opts(&disk_pkg, None, &FigureAuditExtendedOptions::default())
                .unwrap();
        assert_eq!(audit1.missing_alt_text_count, 1);
        assert_eq!(audit1.margin_overflow_count, 1);
        let codes1: Vec<&str> = audit1.figures[0]
            .issues
            .iter()
            .map(|i| i.code.as_str())
            .collect();
        assert!(codes1.contains(&"FIGURE_MISSING_ALT_TEXT"));
        assert!(codes1.contains(&"FIGURE_MARGIN_OVERFLOW"));
        assert!(audit1.figures[0].actual_width_cm.unwrap() > 19.0);
        assert!(audit1.figures[0].printable_width_cm.unwrap() < 17.0);

        // Patch alt-text, title, wrap, align via apply_figure_props
        let mut pkg_edit = DocxPackage::open(&doc_path).unwrap();
        let sel = FigureSelector::Index(0);
        let spec = FigurePropsUpdate {
            descr: Some("Synthetic schematic".to_string()),
            title: Some("Fig 1".to_string()),
            wrap: Some(FigureWrapMode::Square),
            h_align: Some(FigureHAlign::Center),
            ..Default::default()
        };
        let rep1 = apply_figure_props(&mut pkg_edit, &sel, &spec).unwrap();
        assert!(rep1.modified);
        assert!(rep1.descr_updated);
        assert!(rep1.title_updated);
        assert!(rep1.wrap_updated);
        assert!(rep1.align_updated);

        // Zero-touch no-op on identical re-application
        let rep_noop = apply_figure_props(&mut pkg_edit, &sel, &spec).unwrap();
        assert!(!rep_noop.modified);

        // Auto-fix margin overflow
        let fix_rep = apply_figure_fix_overflow(&mut pkg_edit).unwrap();
        assert!(fix_rep.modified);
        assert_eq!(fix_rep.fixed_count, 1);
        commit_package(
            &mut pkg_edit,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let final_pkg = DocxPackage::open(&doc_path).unwrap();
        let audit2 =
            apply_figure_audit_with_opts(&final_pkg, None, &FigureAuditExtendedOptions::default())
                .unwrap();
        assert_eq!(audit2.missing_alt_text_count, 0);
        assert_eq!(audit2.margin_overflow_count, 0);
        let val = crate::commands::build_validate_report(&doc_path).unwrap();
        assert!(val.ok, "expected valid docx: {val:?}");
    }

    #[test]
    fn figure_insert_extended_wires_caption_style_align_and_dedup_name() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_figure_insert_ext_test");
        let dir = _dir_guard.path();
        let doc_path = dir.join("fig_ext.docx");
        crate::commands::apply_new(&doc_path, "blank", "a4", None, None, true).unwrap();

        let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_bytes.extend_from_slice(&600u32.to_be_bytes());
        png_bytes.extend_from_slice(&300u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        let png_path = dir.join("plot.png");
        fs::write(&png_path, &png_bytes).unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let opts = FigureInsertCliOptions {
            wrap: FigureWrapMode::Inline,
            h_align: FigureHAlign::Left,
            name: Some("plot"),
            keep_with_caption: true,
            caption_style: Some("Caption"),
            caption_font: Some("Georgia"),
            caption_font_ea: Some("黑体"),
            caption_size: Some("10pt"),
            caption_bold: Some(true),
            caption_italic: Some(false),
            caption_align: Some("center"),
        };
        let rep1 = apply_figure_insert_extended(
            &mut pkg,
            &png_path,
            None,
            None,
            Some(8.0),
            None,
            Some("Fig. 1 | First panel."),
            Some("First panel"),
            &opts,
        )
        .unwrap();
        let rep2 = apply_figure_insert_extended(
            &mut pkg,
            &png_path,
            None,
            None,
            Some(8.0),
            None,
            Some("Fig. 2 | Second panel."),
            Some("Second panel"),
            &opts,
        )
        .unwrap();
        assert_ne!(rep1.para_index, rep2.para_index);

        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains(r#"name="plot""#), "{doc_xml}");
        assert!(doc_xml.contains(r#"name="plot_2""#), "{doc_xml}");
        assert!(doc_xml.contains(r#"<w:jc w:val="left"/>"#), "{doc_xml}");
        assert!(doc_xml.contains("<w:keepNext/>"), "{doc_xml}");
        assert!(doc_xml.contains(r#"w:ascii="Georgia""#), "{doc_xml}");
        assert!(doc_xml.contains(r#"<w:sz w:val="20"/>"#), "{doc_xml}");
        assert!(doc_xml.contains("<w:b/>"), "{doc_xml}");
        assert!(doc_xml.contains(r#"<w:jc w:val="center"/>"#), "{doc_xml}");
    }
}
