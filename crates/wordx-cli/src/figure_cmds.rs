use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_review::{
    EditOptions, FigureReorderReport, FigureScope, FigureSyncReport, ImageFormat, LinkXrefReport,
    NumberingMode, ParaSelector, RenumberReport, RenumberRule, RichMode, XrefOptions,
    XrefSyncReport, append_image_relationship, build_inline_drawing_xml, build_svg_drawing_xml,
    compute_target_emu, ensure_image_content_type, ensure_svg_content_type,
    insert_figure_paragraph, link_figure_xrefs_with_opts, list_figures, list_xrefs,
    next_doc_pr_id_across_parts, next_media_paths, patch_drawing_dimensions, read_image_info,
    renumber_figures, reorder_figures_by_label, resolve_paragraph, sync_figures_auto_with_opts,
    sync_native_xrefs,
};
use wordx_span::{DocumentIndex, PatchSet, ensure_update_fields, escape_xml_attr};

use crate::commands::{CommitOptions, commit_package};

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
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_figure_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels").ok();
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
            width_cm: f.cx_emu.map(|cx| ((cx as f64 / 360_000.0) * 100.0).round() / 100.0),
            height_cm: f.cy_emu.map(|cy| ((cy as f64 / 360_000.0) * 100.0).round() / 100.0),
            cx_emu: f.cx_emu,
            cy_emu: f.cy_emu,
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
                it.blip_rid.as_deref().unwrap_or("-"),
                it.media_target.as_deref().unwrap_or("-"),
                it.width_cm.unwrap_or(0.0),
                it.height_cm.unwrap_or(0.0),
                it.name
                    .as_deref()
                    .map(|n| format!(" ({n})"))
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
    let image_bytes =
        fs::read(image_path).map_err(|e| format!("failed reading {}: {e}", image_path.display()))?;
    let info = read_image_info(&image_bytes).map_err(|e| e.to_string())?;

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg
        .read_part_string("word/_rels/document.xml.rels")
        .map_err(|e| e.to_string())?;
    let ct_xml = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;

    let figs = list_figures(&doc_xml, Some(&rels_xml)).map_err(|e| e.to_string())?;
    let fig = figs.get(figure_idx).ok_or_else(|| {
        format!(
            "figure index {figure_idx} out of range (document has {} figures)",
            figs.len()
        )
    })?;

    // Compute dimensions: if neither width_cm nor height_cm was specified and
    // existing figure has a width, preserve existing width and adapt height by aspect ratio.
    let (cx_emu, cy_emu) = if width_cm.is_none() && height_cm.is_none() {
        if let Some(old_cx) = fig.cx_emu {
            let aspect = info.width_px as f64 / info.height_px as f64;
            let new_cy = ((old_cx as f64) / aspect).round().max(1.0) as u64;
            (old_cx, new_cy)
        } else {
            compute_target_emu(&info, None, None)
        }
    } else {
        compute_target_emu(&info, width_cm, height_cm)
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

    let (media_path, used_rid, updated_doc_after_rid) =
        if rid_use_count == 1 && same_ext && fig.media_target.is_some() && fig.blip_rid.is_some()
        {
            let mpath = fig.media_target.clone().unwrap();
            let rid = fig.blip_rid.clone().unwrap();
            pkg.set_part_bytes(&mpath, image_bytes);
            (mpath, rid, doc_xml)
        } else {
            let names = pkg.part_names();
            let (mpath, rel_target) = next_media_paths(&names, info.format.ext());
            pkg.set_part_bytes(&mpath, image_bytes);
            let (rels2, new_rid) =
                append_image_relationship(&rels_xml, &rel_target).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/_rels/document.xml.rels", &rels2);

            let updated_doc = if info.format == ImageFormat::Svg {
                let doc_pr_id = next_doc_pr_id_across_parts(&[&doc_xml]);
                let fig_name = image_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Figure");
                let svg_drawing = build_svg_drawing_xml(
                    None,
                    &new_rid,
                    cx_emu,
                    cy_emu,
                    doc_pr_id,
                    fig.name.as_deref().unwrap_or(fig_name),
                    fig.descr.as_deref(),
                );
                let mut patches = PatchSet::new();
                patches.replace(fig.drawing_span, svg_drawing);
                patches.apply(&doc_xml).map_err(|e| e.to_string())?
            } else if let Some(ref old_rid) = fig.blip_rid {
                let d_slice = fig.drawing_span.slice(&doc_xml);
                let old_attr = format!(r#"r:embed="{}""#, escape_xml_attr(old_rid));
                let new_attr = format!(r#"r:embed="{}""#, escape_xml_attr(&new_rid));
                let mut patches = PatchSet::new();
                if d_slice.contains(&old_attr) {
                    patches.replace(fig.drawing_span, d_slice.replacen(&old_attr, &new_attr, 1));
                    patches.apply(&doc_xml).map_err(|e| e.to_string())?
                } else {
                    doc_xml
                }
            } else {
                doc_xml
            };
            (mpath, new_rid, updated_doc)
        };

    // Re-locate figure after any rel/rId patch to update extents cleanly
    let rels_latest = pkg
        .read_part_string("word/_rels/document.xml.rels")
        .map_err(|e| e.to_string())?;
    let figs_after = list_figures(&updated_doc_after_rid, Some(&rels_latest))
        .map_err(|e| e.to_string())?;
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
    let image_bytes =
        fs::read(image_path).map_err(|e| format!("failed reading {}: {e}", image_path.display()))?;
    let info = read_image_info(&image_bytes).map_err(|e| e.to_string())?;
    let (cx_emu, cy_emu) = compute_target_emu(&info, width_cm, height_cm);

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = pkg
        .read_part_string("word/_rels/document.xml.rels")
        .map_err(|e| e.to_string())?;
    let ct_xml = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;

    let after_para_idx = if para.is_some() || anchor.is_some() {
        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
        let sel = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        let target = resolve_paragraph(&idx, &sel).map_err(|e| e.to_string())?;
        Some(target.index)
    } else {
        None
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

    let names = pkg.part_names();
    let (media_path, rel_target) = next_media_paths(&names, info.format.ext());
    pkg.set_part_bytes(&media_path, image_bytes);

    let (rels2, rid) =
        append_image_relationship(&rels_xml, &rel_target).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/_rels/document.xml.rels", &rels2);

    let mut extra_parts = Vec::new();
    for part_name in &names {
        if (part_name.starts_with("word/header") || part_name.starts_with("word/footer"))
            && part_name.ends_with(".xml")
            && let Ok(xml) = pkg.read_part_string(part_name)
        {
            extra_parts.push(xml);
        }
    }
    let mut part_refs = Vec::with_capacity(1 + extra_parts.len());
    part_refs.push(doc_xml.as_str());
    for s in &extra_parts {
        part_refs.push(s.as_str());
    }
    let doc_pr_id = next_doc_pr_id_across_parts(&part_refs);
    let fig_name = image_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Figure");
    let drawing_xml = if info.format == ImageFormat::Svg {
        build_svg_drawing_xml(None, &rid, cx_emu, cy_emu, doc_pr_id, fig_name, descr)
    } else {
        build_inline_drawing_xml(&rid, cx_emu, cy_emu, doc_pr_id, fig_name, descr)
    };
    let (final_doc, inserted_para_idx) =
        insert_figure_paragraph(&doc_xml, &drawing_xml, caption, after_para_idx)
            .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &final_doc);

    let figs_now = list_figures(&final_doc, Some(&rels2)).map_err(|e| e.to_string())?;
    let new_fig_idx = figs_now
        .iter()
        .position(|f| f.para_index == inserted_para_idx)
        .unwrap_or_else(|| figs_now.len().saturating_sub(1));

    Ok(FigureActionReport {
        action: "insert".to_string(),
        figure_index: new_fig_idx,
        para_index: inserted_para_idx,
        media_path,
        rid,
        cx_emu,
        cy_emu,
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
            let (a, b) = trimmed.split_once("->").or_else(|| trimmed.split_once(':')).ok_or_else(|| {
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
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_figure_replace(&mut pkg, figure_idx, image_path, width_cm, height_cm)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;
    rep.dry_run = commit.dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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
pub fn cmd_figure_insert(
    input: &Path,
    output: Option<&Path>,
    image_path: &Path,
    para: Option<&str>,
    anchor: Option<&str>,
    width_cm: Option<f64>,
    height_cm: Option<f64>,
    caption: Option<&str>,
    descr: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_figure_insert(
        &mut pkg,
        image_path,
        para,
        anchor,
        width_cm,
        height_cm,
        caption,
        descr,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;
    rep.dry_run = commit.dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_renumber(
    input: &Path,
    output: Option<&Path>,
    from: Option<usize>,
    delta: Option<isize>,
    map_spec: Option<&str>,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let rule = parse_renumber_rule(from, delta, map_spec)?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_figure_renumber(&mut pkg, &rule, track, author)?;
    let _save_rep = commit_package(&mut pkg, input, dest, track, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Renumbered {} figure reference(s) across {} paragraph(s)",
            rep.replacements, rep.paragraphs_modified
        );
        for c in &rep.changes {
            println!("  p{}: '{}' -> '{}'", c.para_index, c.before, c.after);
        }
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
        chapter: chapter.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        custom_label: custom_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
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
    let parsed_scope = FigureScope::parse(scope).map_err(|e| e.to_string())?;
    let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete: false,
    };
    let (updated, rep) = sync_figures_auto_with_opts(&doc_xml, parsed_scope, &opts, &xref_opts)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    if rep.native_xrefs_updated > 0 {
        enable_update_fields_in_settings(pkg)?;
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_sync(
    input: &Path,
    output: Option<&Path>,
    scope: &str,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_figure_sync(&mut pkg, scope, numbering, chapter, custom_label, track, author)?;
    let _save_rep = commit_package(&mut pkg, input, dest, track, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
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
        if !rep.label_mapping.is_empty() {
            for (old_l, new_l) in &rep.label_mapping {
                println!("  mapping: {old_l} -> {new_l}");
            }
        } else {
            for (old_n, new_n) in &rep.number_mapping {
                println!("  mapping: {old_n} -> {new_n}");
            }
        }
        for d in &rep.dangling_refs {
            println!(
                "  [DANGLING] p{}: ref '{}' ({})",
                d.para_index, d.text, d.reason
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_figure_reorder(
    pkg: &mut DocxPackage,
    scope: &str,
    order_spec: Option<&str>,
    delete_spec: Option<&str>,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
) -> Result<FigureReorderReport, String> {
    let parsed_scope = FigureScope::parse(scope).map_err(|e| e.to_string())?;
    let order_vec = parse_label_list(order_spec);
    let delete_vec = parse_label_list(delete_spec);
    if order_vec.is_empty() && delete_vec.is_empty() {
        return Err("specify at least one of --order <comma-list> or --delete <comma-list>".to_string());
    }
    let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
    let new_order = if order_vec.is_empty() {
        None
    } else {
        Some(order_vec.as_slice())
    };
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete: false,
    };
    let (updated, rep) = reorder_figures_by_label(
        &doc_xml,
        parsed_scope,
        new_order,
        &delete_vec,
        &opts,
        &xref_opts,
    )
    .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    if rep.sync.native_xrefs_updated > 0 {
        enable_update_fields_in_settings(pkg)?;
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_reorder(
    input: &Path,
    output: Option<&Path>,
    scope: &str,
    order_spec: Option<&str>,
    delete_spec: Option<&str>,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_figure_reorder(
        &mut pkg,
        scope,
        order_spec,
        delete_spec,
        numbering,
        chapter,
        custom_label,
        track,
        author,
    )?;
    let _save_rep = commit_package(&mut pkg, input, dest, track, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Reordered figures ({}, deleted={:?}, remaining={}, sync replacements={})",
            rep.sync.numbering_mode,
            rep.deleted_labels,
            rep.sync.figures_detected,
            rep.sync.replacements
        );
        for d in &rep.sync.dangling_refs {
            println!(
                "  [DANGLING] p{}: ref '{}' ({})",
                d.para_index, d.text, d.reason
            );
        }
    }
    Ok(())
}

pub fn apply_figure_link(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    custom_label: Option<&str>,
) -> Result<LinkXrefReport, String> {
    let parsed_scope = FigureScope::parse(scope).map_err(|e| e.to_string())?;
    let xref_opts = build_xref_opts(numbering, None, custom_label)?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) =
        link_figure_xrefs_with_opts(&doc_xml, parsed_scope, &xref_opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    enable_update_fields_in_settings(pkg)?;
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_figure_link(
    input: &Path,
    output: Option<&Path>,
    scope: &str,
    numbering: Option<&str>,
    custom_label: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_figure_link(&mut pkg, scope, numbering, custom_label)?;
    let _save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Linked {} caption SEQ field(s) and {} prose REF field(s) (updateFields=true)",
            rep.captions_linked, rep.prose_refs_linked
        );
    }
    Ok(())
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
                e.kind, e.target, broken_tag, e.display_text
            );
        }
    }
    Ok(())
}

pub fn apply_xref_sync(pkg: &mut DocxPackage) -> Result<XrefSyncReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = sync_native_xrefs(&doc_xml).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    enable_update_fields_in_settings(pkg)?;
    Ok(rep)
}

pub fn cmd_xref_sync(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_xref_sync(&mut pkg)?;
    let _save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated {} SEQ field(s) and {} REF field(s) ({} broken ref(s))",
            rep.seq_updated,
            rep.ref_updated,
            rep.broken_refs.len()
        );
        for d in &rep.broken_refs {
            println!(
                "  [BROKEN] p{}: '{}' ({})",
                d.para_index, d.text, d.reason
            );
        }
    }
    Ok(())
}
