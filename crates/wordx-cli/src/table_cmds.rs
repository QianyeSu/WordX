use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_review::{
    CellMarginsSpec, CellVAlign, CrossDocRenumberOptions, EditOptions, EditReport,
    EquationSyncReport, LinkEquationXrefReport, LinkTableXrefReport, RichMode, TableExportFormat,
    TableExportReport, TableFormulaReport, TableFromCsvOptions, TableFromCsvReport, TableHAlign,
    TablePreset, TablePropsSpec, TableReorderReport, TableScope, TableSyncReport,
    link_equation_xrefs_with_opts, link_table_xrefs_with_opts, reorder_tables_by_label,
    sync_equations_auto_with_opts, sync_tables_auto_with_opts, table_convert_to_text,
    table_delete_row_tracked, table_export, table_from_csv, table_insert_row, table_merge_cells,
    table_set_col_widths, table_set_formula, table_set_props, table_split_cell, table_style_preset,
};
use wordx_span::DocumentIndex;

use crate::commands::{CommitOptions, commit_package};
use crate::figure_cmds::{
    CrossDocUpdateOutcome, apply_cross_docs_renumber, build_xref_opts, parse_label_list,
};

#[derive(Debug, Serialize)]
struct TableWithCrossDocsReport<'a, T: Serialize> {
    #[serde(flatten)]
    primary: &'a T,
    #[serde(skip_serializing_if = "crate::figure_cmds::slice_is_empty")]
    cross_docs: &'a [CrossDocUpdateOutcome],
}

pub fn apply_table_sync(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
) -> Result<TableSyncReport, String> {
    let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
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
        word_diff: true,
        preserve_heading_props: false,
    };
    let (updated, rep) = sync_tables_auto_with_opts(&doc_xml, parsed_scope, &opts, &xref_opts)
        .map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_sync(
    input: &Path,
    output: Option<&Path>,
    scope: &str,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    cross_docs: &[PathBuf],
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_sync(
        &mut pkg,
        scope,
        numbering,
        chapter,
        custom_label,
        track,
        author,
    )?;
    let _save_rep = commit_package(&mut pkg, input, dest, track, commit.clone())?;
    let cross_reports = if cross_docs.is_empty() {
        Vec::new()
    } else {
        let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
        let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
        apply_cross_docs_renumber(
            cross_docs,
            "table",
            &rep.number_mapping,
            &CrossDocRenumberOptions {
                table_scope: Some(parsed_scope),
                numbering: xref_opts.numbering,
                chapter: xref_opts.chapter,
                custom_label: xref_opts.custom_label,
                track_changes: track,
                author: author.to_string(),
                ..Default::default()
            },
            &commit,
        )?
    };

    if json_out {
        if cross_reports.is_empty() {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&TableWithCrossDocsReport {
                    primary: &rep,
                    cross_docs: &cross_reports,
                })
                .map_err(|e| e.to_string())?
            );
        }
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Synced {:?} table scope ({}): {} table(s), {} replacement(s) across {} paragraph(s), {} native xref(s), {} dangling ref(s)",
            rep.scope,
            rep.numbering_mode,
            rep.tables_detected,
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
        for cd in &cross_reports {
            println!(
                "  [cross-doc] {}: {} replacement(s) across {} paragraph(s)",
                cd.file, cd.report.replacements, cd.report.paragraphs_modified
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_table_reorder(
    pkg: &mut DocxPackage,
    scope: &str,
    order_spec: Option<&str>,
    delete_spec: Option<&str>,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    track: bool,
    author: &str,
) -> Result<TableReorderReport, String> {
    let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
    let order_vec = parse_label_list(order_spec);
    let delete_vec = parse_label_list(delete_spec);
    if order_vec.is_empty() && delete_vec.is_empty() {
        return Err(
            "specify at least one of --order <comma-list> or --delete <comma-list>".to_string(),
        );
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
        word_diff: true,
        preserve_heading_props: false,
    };
    let (updated, rep) = reorder_tables_by_label(
        &doc_xml,
        parsed_scope,
        new_order,
        &delete_vec,
        &opts,
        &xref_opts,
    )
    .map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_reorder(
    input: &Path,
    output: Option<&Path>,
    scope: &str,
    order_spec: Option<&str>,
    delete_spec: Option<&str>,
    numbering: Option<&str>,
    chapter: Option<&str>,
    custom_label: Option<&str>,
    cross_docs: &[PathBuf],
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_reorder(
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
    let cross_reports = if cross_docs.is_empty() {
        Vec::new()
    } else {
        let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
        let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
        apply_cross_docs_renumber(
            cross_docs,
            "table",
            &rep.sync.number_mapping,
            &CrossDocRenumberOptions {
                deleted_numbers: rep.deleted.clone(),
                table_scope: Some(parsed_scope),
                numbering: xref_opts.numbering,
                chapter: xref_opts.chapter,
                custom_label: xref_opts.custom_label,
                track_changes: track,
                author: author.to_string(),
                ..Default::default()
            },
            &commit,
        )?
    };

    if json_out {
        if cross_reports.is_empty() {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&TableWithCrossDocsReport {
                    primary: &rep,
                    cross_docs: &cross_reports,
                })
                .map_err(|e| e.to_string())?
            );
        }
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Reordered tables ({}, deleted={:?}, remaining={}, sync replacements={})",
            rep.sync.numbering_mode,
            rep.deleted_labels,
            rep.sync.tables_detected,
            rep.sync.replacements
        );
        for d in &rep.sync.dangling_refs {
            println!(
                "  [DANGLING] p{}: ref '{}' ({})",
                d.para_index, d.text, d.reason
            );
        }
        for cd in &cross_reports {
            println!(
                "  [cross-doc] {}: {} replacement(s) across {} paragraph(s)",
                cd.file, cd.report.replacements, cd.report.paragraphs_modified
            );
        }
    }
    Ok(())
}

pub fn apply_table_link(
    pkg: &mut DocxPackage,
    scope: &str,
    numbering: Option<&str>,
    custom_label: Option<&str>,
) -> Result<LinkTableXrefReport, String> {
    let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
    let xref_opts = build_xref_opts(numbering, None, custom_label)?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = link_table_xrefs_with_opts(&doc_xml, parsed_scope, &xref_opts)
        .map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_link(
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
    let rep = apply_table_link(&mut pkg, scope, numbering, custom_label)?;
    let _save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Linked {} table caption SEQ field(s) and {} prose REF field(s) (quiet-open)",
            rep.captions_linked, rep.prose_refs_linked
        );
    }
    Ok(())
}

pub fn apply_table_style(
    pkg: &mut DocxPackage,
    table_idx: usize,
    preset: &str,
) -> Result<EditReport, String> {
    apply_table_style_with_opts(pkg, table_idx, preset, true, true)
}

pub fn apply_table_style_with_opts(
    pkg: &mut DocxPackage,
    table_idx: usize,
    preset: &str,
    repeat_header: bool,
    cant_split: bool,
) -> Result<EditReport, String> {
    let parsed = TablePreset::parse(preset).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = table_style_preset(&doc_xml, table_idx, parsed, repeat_header, cant_split)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_style(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    preset: &str,
    repeat_header: bool,
    cant_split: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_style_with_opts(&mut pkg, table_idx, preset, repeat_header, cant_split)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Styled table {table_idx} with preset '{preset}' ({} cells updated) -> {}",
            rep.replacements,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would style table {table_idx} with preset '{preset}' ({} cells).",
            rep.replacements
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_table_insert_row(
    pkg: &mut DocxPackage,
    table_idx: usize,
    before_row: usize,
    cells: &[String],
    markup: bool,
    track: bool,
    author: &str,
) -> Result<EditReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if markup {
            RichMode::Markup
        } else {
            RichMode::Plain
        },
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };
    let (updated, rep) = table_insert_row(&doc_xml, table_idx, before_row, cells, &opts)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_insert_row(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    before_row: usize,
    cells_raw: &str,
    delimiter: &str,
    markup: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let cells: Vec<String> = cells_raw.split(delimiter).map(str::to_string).collect();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_insert_row(
        &mut pkg, table_idx, before_row, &cells, markup, track, author,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Inserted row before row {before_row} ({} cells) into table {table_idx} -> {}",
            cells.len(),
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would insert row before row {before_row} ({} cells) into table {table_idx}.",
            cells.len()
        );
    }
    Ok(())
}

pub fn apply_table_delete_row_tracked(
    pkg: &mut DocxPackage,
    table_idx: usize,
    row_idx: usize,
    allow_citation_delete: bool,
    track: bool,
    author: &str,
) -> Result<EditReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete,
        word_diff: true,
        preserve_heading_props: false,
    };
    let (updated, rep) =
        table_delete_row_tracked(&doc_xml, table_idx, row_idx, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

pub fn apply_table_delete_row_with_opts(
    pkg: &mut DocxPackage,
    table_idx: usize,
    row_idx: usize,
    allow_citation_delete: bool,
) -> Result<EditReport, String> {
    apply_table_delete_row_tracked(
        pkg,
        table_idx,
        row_idx,
        allow_citation_delete,
        false,
        "WordX",
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_delete_row_tracked(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    row_idx: usize,
    allow_citation_delete: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_delete_row_tracked(
        &mut pkg,
        table_idx,
        row_idx,
        allow_citation_delete,
        track,
        author,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        let verb = if track { "Marked deleted" } else { "Deleted" };
        println!(
            "[OK] {verb} row {row_idx} from table {table_idx} -> {}",
            sr.destination.display()
        );
    } else {
        let verb = if track {
            "Would mark deleted"
        } else {
            "Would delete"
        };
        println!("[DRY-RUN] {verb} row {row_idx} from table {table_idx}.");
    }
    Ok(())
}

#[allow(dead_code)]
pub fn cmd_table_delete_row(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    row_idx: usize,
    allow_citation_delete: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_table_delete_row_tracked(
        input,
        output,
        table_idx,
        row_idx,
        allow_citation_delete,
        false,
        "WordX",
        commit,
        json_out,
    )
}

#[derive(Debug, Clone, Serialize)]
pub struct TableConvertToTextReport {
    pub action: String,
    pub table_idx: usize,
    pub paragraphs_extracted: usize,
}

pub fn apply_table_convert_to_text(
    pkg: &mut DocxPackage,
    table_idx: usize,
) -> Result<TableConvertToTextReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (updated, paragraphs_extracted) =
        table_convert_to_text(&doc_xml, &idx, table_idx).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(TableConvertToTextReport {
        action: "table_convert_to_text".to_string(),
        table_idx,
        paragraphs_extracted,
    })
}

pub fn cmd_table_convert_to_text(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_convert_to_text(&mut pkg, table_idx)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Converted table {table_idx} to {} paragraph(s) -> {}",
            rep.paragraphs_extracted,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would convert table {table_idx} to {} paragraph(s).",
            rep.paragraphs_extracted
        );
    }
    Ok(())
}

pub fn apply_eq_sync(
    pkg: &mut DocxPackage,
    numbering: Option<&str>,
    track: bool,
    author: &str,
) -> Result<EquationSyncReport, String> {
    let xref_opts = build_xref_opts(numbering, None, None)?;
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
    let (updated, rep) =
        sync_equations_auto_with_opts(&doc_xml, &opts, &xref_opts).map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }
    Ok(rep)
}

pub fn cmd_eq_sync(
    input: &Path,
    output: Option<&Path>,
    numbering: Option<&str>,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_eq_sync(&mut pkg, numbering, track, author)?;
    let _save_rep = commit_package(&mut pkg, input, dest, track, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Synced {} equation(s) ({}): {} eqArr updated, {} replacement(s) across {} paragraph(s), {} native xref(s), {} dangling ref(s)",
            rep.equations_detected,
            rep.numbering_mode,
            rep.eq_arr_updated,
            rep.replacements,
            rep.paragraphs_modified,
            rep.native_xrefs_updated,
            rep.dangling_refs.len()
        );
        if !rep.label_mapping.is_empty() {
            for (old_l, new_l) in &rep.label_mapping {
                println!("  mapping: ({old_l}) -> ({new_l})");
            }
        } else {
            for (old_n, new_n) in &rep.number_mapping {
                println!("  mapping: ({old_n}) -> ({new_n})");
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

pub fn apply_eq_link(
    pkg: &mut DocxPackage,
    numbering: Option<&str>,
) -> Result<LinkEquationXrefReport, String> {
    let xref_opts = build_xref_opts(numbering, None, None)?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) =
        link_equation_xrefs_with_opts(&doc_xml, &xref_opts).map_err(|e| e.to_string())?;
    if updated != doc_xml {
        pkg.set_part_string("word/document.xml", &updated);
    }
    Ok(rep)
}

pub fn cmd_eq_link(
    input: &Path,
    output: Option<&Path>,
    numbering: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_eq_link(&mut pkg, numbering)?;
    let _save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if commit.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Linked {} equation(s) and {} prose REF field(s) (quiet-open)",
            rep.equations_linked, rep.prose_refs_linked
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct TableMergeReport {
    pub table: usize,
    pub r1: usize,
    pub c1: usize,
    pub r2: usize,
    pub c2: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_table_merge(
    pkg: &mut DocxPackage,
    table_idx: usize,
    r1: usize,
    c1: usize,
    r2: usize,
    c2: usize,
) -> Result<(), String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated =
        table_merge_cells(&doc_xml, table_idx, r1, c1, r2, c2).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_merge(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    r1: usize,
    c1: usize,
    r2: usize,
    c2: usize,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_table_merge(&mut pkg, table_idx, r1, c1, r2, c2)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let rep = TableMergeReport {
        table: table_idx,
        r1,
        c1,
        r2,
        c2,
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
            "{prefix} Merged table {table_idx} cells ({r1},{c1})..({r2},{c2}){}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct TableSplitReport {
    pub table: usize,
    pub row: usize,
    pub col: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_table_split(
    pkg: &mut DocxPackage,
    table_idx: usize,
    row: usize,
    col: usize,
) -> Result<(), String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated = table_split_cell(&doc_xml, table_idx, row, col).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_split(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    row: usize,
    col: usize,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_table_split(&mut pkg, table_idx, row, col)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let rep = TableSplitReport {
        table: table_idx,
        row,
        col,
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
            "{prefix} Split table {table_idx} cell ({row},{col}){}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct TableWidthsReport {
    pub table: usize,
    pub widths: Vec<u32>,
    pub percent: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn parse_u32_list(raw: &str, flag: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = trimmed
            .parse::<u32>()
            .map_err(|_| format!("invalid integer '{trimmed}' in {flag}"))?;
        out.push(val);
    }
    if out.is_empty() {
        return Err(format!("{flag} cannot be empty"));
    }
    Ok(out)
}

pub fn apply_table_widths(
    pkg: &mut DocxPackage,
    table_idx: usize,
    widths: &[u32],
    is_percent: bool,
) -> Result<(), String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let updated = table_set_col_widths(&doc_xml, table_idx, widths, is_percent, 9026)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_widths(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    widths_raw: &str,
    is_percent: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let widths = parse_u32_list(widths_raw, "--widths")?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_table_widths(&mut pkg, table_idx, &widths, is_percent)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let rep = TableWidthsReport {
        table: table_idx,
        widths,
        percent: is_percent,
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
            "{prefix} Updated table {table_idx} column widths (percent={is_percent}){}",
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn parse_usize_list(raw: &str, flag: &str) -> Result<Vec<usize>, String> {
    const MAX_RANGE_SPAN: usize = 100_000;
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((a, b)) = trimmed.split_once("..").or_else(|| trimmed.split_once('-')) {
            let a_t = a.trim();
            let b_t = b.trim();
            if a_t.is_empty() || b_t.is_empty() {
                return Err(format!(
                    "invalid range '{trimmed}' in {flag} (expected N-M or N..M)"
                ));
            }
            let start = a_t
                .parse::<usize>()
                .map_err(|_| format!("invalid range start '{a_t}' in {flag}"))?;
            let end = b_t
                .parse::<usize>()
                .map_err(|_| format!("invalid range end '{b_t}' in {flag}"))?;
            if start > end {
                return Err(format!(
                    "invalid range '{trimmed}' in {flag}: start ({start}) > end ({end})"
                ));
            }
            if end - start > MAX_RANGE_SPAN {
                return Err(format!(
                    "range '{trimmed}' in {flag} exceeds maximum span ({MAX_RANGE_SPAN})"
                ));
            }
            for idx in start..=end {
                out.push(idx);
            }
        } else {
            let val = trimmed
                .parse::<usize>()
                .map_err(|_| format!("invalid integer '{trimmed}' in {flag}"))?;
            out.push(val);
        }
    }
    if out.is_empty() {
        return Err(format!("{flag} cannot be empty"));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn build_table_props_spec(
    rows: Option<Vec<usize>>,
    cols: Option<Vec<usize>>,
    tbl_header: Option<bool>,
    cant_split: Option<bool>,
    shading: Option<&str>,
    v_align: Option<&str>,
    h_align: Option<&str>,
    preset: Option<&str>,
    margin: Option<u32>,
    margin_top: Option<u32>,
    margin_bottom: Option<u32>,
    margin_left: Option<u32>,
    margin_right: Option<u32>,
    fit_text: Option<bool>,
) -> Result<TablePropsSpec, String> {
    let parsed_valign = v_align
        .map(CellVAlign::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let parsed_halign = h_align
        .map(TableHAlign::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let parsed_preset = preset
        .map(TablePreset::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let parsed_shading = shading.map(|s| {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("clear") {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let top = margin_top.or(margin);
    let bottom = margin_bottom.or(margin);
    let left = margin_left.or(margin);
    let right = margin_right.or(margin);
    let cell_margins = if top.is_some() || bottom.is_some() || left.is_some() || right.is_some() {
        Some(CellMarginsSpec {
            top,
            bottom,
            left,
            right,
        })
    } else {
        None
    };

    Ok(TablePropsSpec {
        rows,
        cols,
        tbl_header,
        cant_split,
        shading: parsed_shading,
        v_align: parsed_valign,
        h_align: parsed_halign,
        preset: parsed_preset,
        cell_margins,
        fit_text,
    })
}

pub fn apply_table_props(
    pkg: &mut DocxPackage,
    table_idx: usize,
    spec: &TablePropsSpec,
) -> Result<EditReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = table_set_props(&doc_xml, table_idx, spec).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_props(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    rows_raw: Option<&str>,
    cols_raw: Option<&str>,
    tbl_header: Option<bool>,
    cant_split: Option<bool>,
    shading: Option<&str>,
    v_align: Option<&str>,
    h_align: Option<&str>,
    preset: Option<&str>,
    margin: Option<u32>,
    margin_top: Option<u32>,
    margin_bottom: Option<u32>,
    margin_left: Option<u32>,
    margin_right: Option<u32>,
    fit_text: Option<bool>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let rows = rows_raw
        .map(|r| parse_usize_list(r, "--rows"))
        .transpose()?;
    let cols = cols_raw
        .map(|c| parse_usize_list(c, "--cols"))
        .transpose()?;
    let spec = build_table_props_spec(
        rows,
        cols,
        tbl_header,
        cant_split,
        shading,
        v_align,
        h_align,
        preset,
        margin,
        margin_top,
        margin_bottom,
        margin_left,
        margin_right,
        fit_text,
    )?;

    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_props(&mut pkg, table_idx, &spec)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct TablePropsCliReport {
        table: usize,
        updates: usize,
        dry_run: bool,
        destination: Option<String>,
    }
    let out = TablePropsCliReport {
        table: table_idx,
        updates: rep.replacements,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated table {table_idx} properties ({} update(s)){}",
            out.updates,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_table_set_formula(
    pkg: &mut DocxPackage,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    expr: &str,
) -> Result<TableFormulaReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = table_set_formula(&doc_xml, table_idx, row_idx, col_idx, expr)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_set_formula(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    expr: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_set_formula(&mut pkg, table_idx, row_idx, col_idx, expr)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct TableFormulaCliReport {
        #[serde(flatten)]
        report: TableFormulaReport,
        dry_run: bool,
        destination: Option<String>,
    }
    let out = TableFormulaCliReport {
        report: rep,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Set formula {} = {} (from {} cell(s), quiet-open) at t{table_idx} r{row_idx} c{col_idx}{}",
            out.report.expr,
            out.report.cached_value,
            out.report.cells_evaluated,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn resolve_table_export_format(
    format_raw: Option<&str>,
    output: Option<&Path>,
) -> Result<TableExportFormat, String> {
    if let Some(raw) = format_raw {
        return TableExportFormat::parse(raw).map_err(|e| e.to_string());
    }
    if let Some(ext) = output.and_then(|p| p.extension()).and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "tsv" => return Ok(TableExportFormat::Tsv),
            "md" | "markdown" => return Ok(TableExportFormat::Md),
            "json" => return Ok(TableExportFormat::Json),
            "csv" => return Ok(TableExportFormat::Csv),
            _ => {}
        }
    }
    Ok(TableExportFormat::Csv)
}

pub fn apply_table_export(
    pkg: &DocxPackage,
    table_idx: usize,
    format: TableExportFormat,
) -> Result<TableExportReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    table_export(&doc_xml, table_idx, format).map_err(|e| e.to_string())
}

pub fn cmd_table_export(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    format_raw: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let format = resolve_table_export_format(format_raw, output)?;
    let pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_export(&pkg, table_idx, format)?;

    if let Some(out_path) = output {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(out_path, rep.content.as_bytes()).map_err(|e| e.to_string())?;
    }

    if json_out {
        #[derive(Serialize)]
        struct TableExportCliOut {
            #[serde(flatten)]
            report: TableExportReport,
            #[serde(skip_serializing_if = "Option::is_none")]
            output: Option<String>,
        }
        let out = TableExportCliOut {
            report: rep,
            output: output.map(|p| p.display().to_string()),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else if let Some(out_path) = output {
        println!(
            "[OK] Exported table {table_idx} ({}x{}, {}) -> {}",
            rep.rows,
            rep.cols,
            rep.format.as_str(),
            out_path.display()
        );
    } else if !rep.content.is_empty() {
        println!("{}", rep.content);
    }
    Ok(())
}

pub fn apply_table_from_csv(
    pkg: &mut DocxPackage,
    csv_text: &str,
    after: Option<&str>,
    preset_raw: Option<&str>,
    has_header: bool,
    delimiter: char,
) -> Result<TableFromCsvReport, String> {
    let preset = preset_raw
        .map(TablePreset::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let opts = TableFromCsvOptions {
        after: after.map(str::to_string),
        preset,
        has_header,
        delimiter,
    };
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = table_from_csv(&doc_xml, csv_text, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

pub fn resolve_csv_delimiter(
    delimiter_raw: Option<&str>,
    csv_path: Option<&Path>,
) -> Result<char, String> {
    if let Some(raw) = delimiter_raw {
        if raw == "\\t" || raw.eq_ignore_ascii_case("tab") {
            return Ok('\t');
        }
        let mut chars = raw.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(c);
        }
        return Err(format!(
            "invalid delimiter '{raw}' (expected single character or \\t)"
        ));
    }
    if csv_path
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
    {
        return Ok('\t');
    }
    Ok(',')
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_from_csv(
    input: &Path,
    output: Option<&Path>,
    csv_path: &Path,
    after: Option<&str>,
    preset_raw: Option<&str>,
    has_header: bool,
    delimiter_raw: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let csv_text = wordx_span::read_text_file_bom_aware(csv_path)
        .map_err(|e| format!("failed to read CSV file {}: {e}", csv_path.display()))?;
    let delimiter = resolve_csv_delimiter(delimiter_raw, Some(csv_path))?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_table_from_csv(
        &mut pkg, &csv_text, after, preset_raw, has_header, delimiter,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    #[derive(Serialize)]
    struct TableFromCsvCliOut {
        #[serde(flatten)]
        report: TableFromCsvReport,
        dry_run: bool,
        destination: Option<String>,
    }
    let out = TableFromCsvCliOut {
        report: rep,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Inserted table #{} ({}x{}) from CSV{}",
            out.report.table_idx,
            out.report.rows,
            out.report.cols,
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
    use crate::commands::{apply_new, build_validate_report};
    use std::fs;

    #[test]
    fn table_style_presets_props_and_formula_create_settings_and_validate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_tbl_cmds");
        let dir = _dir_guard.path();
        let path = dir.join("tbl.docx");

        apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="8000" w:type="dxa"/><w:tblLook w:val="04A0"/></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Val</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>X</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>12</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Y</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>18</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Sum</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl><w:sectPr/></w:body></w:document>"#,
        );
        pkg.set_part_string("word/document.xml", doc_xml);
        // Strip settings.xml & its references so set-formula tests clean creation from scratch.
        pkg.remove_part("word/settings.xml");
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                r#"<Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>"#,
                "",
            ),
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        let cleaned_rels = rels
            .split("<Relationship ")
            .filter(|seg| !seg.contains("relationships/settings"))
            .collect::<Vec<_>>()
            .join("<Relationship ");
        pkg.set_part_string("word/_rels/document.xml.rels", &cleaned_rels);

        let apa_rep = apply_table_style_with_opts(&mut pkg, 0, "apa", true, true).unwrap();
        assert_eq!(apa_rep.action, "table_style_apa");

        let spec = build_table_props_spec(
            None,
            None,
            None,
            None,
            None,
            None,
            Some("center"),
            Some("ieee"),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        apply_table_props(&mut pkg, 0, &spec).unwrap();

        let f_rep = apply_table_set_formula(&mut pkg, 0, 3, 1, "SUM(ABOVE)").unwrap();
        assert_eq!(f_rep.cached_value, "30");
        assert!(!pkg.has_part("word/settings.xml"));

        pkg.save_atomic(
            &path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let val = build_validate_report(&path).unwrap();
        assert!(val.ok, "validation failed: {:?}", val.part_errors);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn table_export_and_from_csv_cli_roundtrip_passes_validate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_tbl_csv");
        let dir = _dir_guard.path();
        let path = dir.join("doc.docx");
        let csv_path = dir.join("data.csv");
        let out_tsv = dir.join("exported.tsv");

        apply_new(&path, "blank", "a4", None, None, true).unwrap();
        fs::write(
            &csv_path,
            "\"Region, Name\",Mean,Note\n\"North \"\"Arctic\"\"\",1.25,\"Line A\nLine B\"\nSouth,0.75,中文测试\n",
        )
        .unwrap();

        cmd_table_from_csv(
            &path,
            None,
            &csv_path,
            Some("p0"),
            Some("three-line"),
            true,
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        cmd_table_export(&path, Some(&out_tsv), 0, None, false).unwrap();
        let tsv_raw = fs::read_to_string(&out_tsv).unwrap();
        let parsed = wordx_review::parse_delimited_csv(&tsv_raw, '\t').unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], vec!["Region, Name", "Mean", "Note"]);
        assert_eq!(
            parsed[1],
            vec!["North \"Arctic\"", "1.25", "Line A\nLine B"]
        );
        assert_eq!(parsed[2], vec!["South", "0.75", "中文测试"]);

        let pkg_exp = DocxPackage::open(&path).unwrap();
        let json_rep = apply_table_export(&pkg_exp, 0, TableExportFormat::Json).unwrap();
        let json_matrix: Vec<Vec<String>> = serde_json::from_str(&json_rep.content).unwrap();
        assert_eq!(json_matrix, parsed);

        let val = build_validate_report(&path).unwrap();
        assert!(val.ok, "validation failed: {:?}", val.part_errors);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_tracked_delete_row_and_convert_to_text_validate_cleanly() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_table_track_unwrap");
        let dir = _dir_guard.path();
        let path = dir.join("tbl.docx");
        let csv_path = dir.join("tbl.csv");
        let converted_path = dir.join("converted.docx");

        apply_new(&path, "blank", "a4", Some("Doc"), Some("Author"), false).unwrap();
        fs::write(&csv_path, "Metric,Value\nAlpha,1.0\nBeta,2.0\n").unwrap();
        cmd_table_from_csv(
            &path,
            None,
            &csv_path,
            Some("p0"),
            Some("three-line"),
            true,
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        cmd_table_delete_row_tracked(
            &path,
            None,
            0,
            1,
            false,
            true,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_del = DocxPackage::open(&path).unwrap();
        let doc_del = pkg_del.read_part_string("word/document.xml").unwrap();
        assert!(doc_del.contains("<w:trPr>"));
        assert!(doc_del.contains("<w:delText>Alpha</w:delText>"));
        let val_del = build_validate_report(&path).unwrap();
        assert!(
            val_del.ok,
            "tracked delete validate failed: {:?}",
            val_del.part_errors
        );

        // Convert-to-text into separate output preserves Track Changes and validates cleanly.
        cmd_table_convert_to_text(
            &path,
            Some(&converted_path),
            0,
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let pkg_conv = DocxPackage::open(&converted_path).unwrap();
        let doc_conv = pkg_conv.read_part_string("word/document.xml").unwrap();
        assert!(!doc_conv.contains("<w:tbl>"));
        assert!(doc_conv.contains("<w:delText>Alpha</w:delText>"));
        let val_conv = build_validate_report(&converted_path).unwrap();
        assert!(
            val_conv.ok,
            "convert-to-text validate failed: {:?}",
            val_conv.part_errors
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_table_from_csv_handles_utf8_and_utf16le_bom_with_crlf() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_table_csv_bom");
        let dir = _dir_guard.path();
        let doc_path = dir.join("tbl.docx");
        let csv_u8_path = dir.join("u8.csv");
        let csv_le_path = dir.join("le.csv");

        apply_new(&doc_path, "blank", "a4", Some("Doc"), Some("Author"), false).unwrap();

        let csv_payload = "Metric,Notes\r\n\"Line1\r\nLine2\",42\r\n";
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(csv_payload.as_bytes());
        fs::write(&csv_u8_path, &utf8_bom).unwrap();

        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in csv_payload.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&csv_le_path, &utf16_le).unwrap();

        cmd_table_from_csv(
            &doc_path,
            None,
            &csv_u8_path,
            Some("p0"),
            Some("grid"),
            true,
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        cmd_table_from_csv(
            &doc_path,
            None,
            &csv_le_path,
            Some("p0"),
            Some("grid"),
            true,
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let tbl_start = doc_xml.find("<w:tbl>").unwrap();
        let tbl_end = doc_xml.rfind("</w:tbl>").unwrap() + "</w:tbl>".len();
        let tbl_xml = &doc_xml[tbl_start..tbl_end];
        assert!(!tbl_xml.contains('\r'));
        assert!(tbl_xml.contains("<w:t>Metric</w:t>"));
        assert!(tbl_xml.contains("<w:t>Line1</w:t>"));
        assert!(tbl_xml.contains("<w:t>Line2</w:t>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_usize_list_and_table_props_fit_text_false_work() {
        assert_eq!(parse_usize_list("1-3", "--rows").unwrap(), vec![1, 2, 3]);
        assert_eq!(
            parse_usize_list("1-6", "--rows").unwrap(),
            vec![1, 2, 3, 4, 5, 6]
        );
        assert_eq!(parse_usize_list("0..2", "--cols").unwrap(), vec![0, 1, 2]);
        assert_eq!(
            parse_usize_list("0,2-4", "--cols").unwrap(),
            vec![0, 2, 3, 4]
        );
        for bad in ["", ",", "3-1", "1-", "-2", "abc"] {
            assert!(
                parse_usize_list(bad, "--rows").is_err(),
                "expected error for '{bad}'"
            );
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_tbl_fit_text");
        let dir = _dir_guard.path();
        let path = dir.join("tbl_fit.docx");
        apply_new(&path, "blank", "a4", Some("Tbl"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
                r#"<w:tr><w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>H</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"<w:tr><w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"<w:tr><w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"</w:tbl><w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        cmd_table_props(
            &path,
            None,
            0,
            Some("1-2"),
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
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_after = DocxPackage::open(&path).unwrap();
        let xml = pkg_after.read_part_string("word/document.xml").unwrap();
        assert_eq!(xml.matches("<w:tcFitText/>").count(), 1);
    }
}
