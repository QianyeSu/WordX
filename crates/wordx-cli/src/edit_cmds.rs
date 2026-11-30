use std::path::Path;

use regex::Regex;
use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_review::{
    EditOptions, ParaSelector, RichMode, accept_all_revisions, edit_delete_paragraph,
    edit_insert_paragraph, edit_replace_text, parse_comments, table_append_row, table_set_cell,
    toggle_checkbox,
};
use wordx_span::{DocumentIndex, parse_table_structure};

use crate::commands::{
    CommitOptions, ReadFormat, ReadView, commit_package, render_paragraph_compact,
    strip_comments_from_package,
};

#[derive(Debug, Serialize)]
struct SearchHit {
    para_idx: usize,
    in_table: bool,
    style: Option<String>,
    text: String,
}

pub fn cmd_search(
    path: &Path,
    pattern: &str,
    use_regex: bool,
    view: ReadView,
    json_out: bool,
) -> Result<(), String> {
    let re = if use_regex {
        Some(Regex::new(pattern).map_err(|e| format!("invalid regex '{pattern}': {e}"))?)
    } else {
        None
    };

    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let mut hits = Vec::new();
    for p in &idx.paragraphs {
        let p_xml = p.span.slice(&doc_xml);
        let rendered = render_paragraph_compact(p_xml, view);
        let matched = match &re {
            Some(r) => r.is_match(&rendered),
            None => rendered.contains(pattern),
        };
        if matched {
            hits.push(SearchHit {
                para_idx: p.index,
                in_table: p.in_table,
                style: p.style.clone(),
                text: rendered,
            });
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&hits).map_err(|e| e.to_string())?
        );
    } else if hits.is_empty() {
        println!("No matches for '{pattern}'.");
    } else {
        println!("Found {} matching paragraph(s):", hits.len());
        for h in hits {
            let tbl = if h.in_table { " [tbl]" } else { "" };
            println!("[p{}{tbl}] {}", h.para_idx, h.text);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_replace(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    old: &str,
    new: &str,
    all: bool,
    plain: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if plain { RichMode::Plain } else { RichMode::Markup },
        allow_citation_delete: false,
    };

    let (updated, rep) =
        edit_replace_text(&doc_xml, &idx, &selector, old, new, all, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Replaced {} occurrence(s) in p{} (track={}) -> {}",
            rep.replacements,
            rep.para_idx,
            rep.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would replace {} occurrence(s) in p{} (track={}).",
            rep.replacements, rep.para_idx, rep.track_changes
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_insert(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    before: bool,
    text: &str,
    plain: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if plain { RichMode::Plain } else { RichMode::Markup },
        allow_citation_delete: false,
    };

    let (updated, rep) =
        edit_insert_paragraph(&doc_xml, &idx, &selector, before, text, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] {} relative to p{} (track={}) -> {}",
            rep.action,
            rep.para_idx,
            rep.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would {} relative to p{} (track={}).",
            rep.action, rep.para_idx, rep.track_changes
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_delete(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    track: bool,
    author: &str,
    allow_citation_delete: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Plain,
        allow_citation_delete,
    };

    let (updated, rep) =
        edit_delete_paragraph(&doc_xml, &idx, &selector, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Deleted p{} (track={}) -> {}",
            rep.para_idx,
            rep.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would delete p{} (track={}).",
            rep.para_idx, rep.track_changes
        );
    }
    Ok(())
}

pub fn cmd_table_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&idx.tables).map_err(|e| e.to_string())?
        );
    } else if idx.tables.is_empty() {
        println!("No tables found.");
    } else {
        println!("Found {} table(s):", idx.tables.len());
        for t in &idx.tables {
            println!("  table {}: {} row(s) x {} col(s)", t.index, t.rows, t.cols);
        }
    }
    Ok(())
}

pub fn cmd_table_read(path: &Path, table_idx: usize, format: ReadFormat) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let tbl = idx
        .tables
        .get(table_idx)
        .ok_or_else(|| format!("table index {table_idx} out of range (0..{})", idx.tables.len()))?;
    let rows = parse_table_structure(&doc_xml, tbl.span).map_err(|e| e.to_string())?;

    match format {
        ReadFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?
            );
        }
        ReadFormat::Md => {
            for r in &rows {
                let cells: Vec<String> = r
                    .cells
                    .iter()
                    .enumerate()
                    .map(|(c_i, c)| format!("[r{}c{}] {}", r.row_idx, c_i, c.text.replace('\n', " / ")))
                    .collect();
                println!("| {} |", cells.join(" | "));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_set_cell(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    text: &str,
    markup: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if markup { RichMode::Markup } else { RichMode::Plain },
        allow_citation_delete: false,
    };

    let (updated, _) =
        table_set_cell(&doc_xml, &idx, table_idx, row_idx, col_idx, text, &opts)
            .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    if let Some(sr) = commit_package(&mut pkg, input, dest, track, commit)? {
        println!(
            "[OK] Updated table {table_idx} cell ({row_idx}, {col_idx}) -> {}",
            sr.destination.display()
        );
    } else {
        println!("[DRY-RUN] Would update table {table_idx} cell ({row_idx}, {col_idx}).");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_append_row(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    cells_raw: &str,
    delimiter: &str,
    markup: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let cells: Vec<String> = cells_raw.split(delimiter).map(|s| s.to_string()).collect();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if markup { RichMode::Markup } else { RichMode::Plain },
        allow_citation_delete: false,
    };

    let (updated, _) =
        table_append_row(&doc_xml, &idx, table_idx, &cells, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    if let Some(sr) = commit_package(&mut pkg, input, dest, track, commit)? {
        println!(
            "[OK] Appended row ({} cells) to table {table_idx} -> {}",
            cells.len(),
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would append row ({} cells) to table {table_idx}.",
            cells.len()
        );
    }
    Ok(())
}

pub fn cmd_table_checkbox(
    input: &Path,
    output: Option<&Path>,
    label: &str,
    checked: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Plain,
        allow_citation_delete: false,
    };

    let (updated, rep) =
        toggle_checkbox(&doc_xml, &idx, label, checked, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    if let Some(sr) = commit_package(&mut pkg, input, dest, track, commit)? {
        println!(
            "[OK] Set checkbox '{label}' checked={checked} in p{} ({} change) -> {}",
            rep.para_idx,
            rep.replacements,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would set checkbox '{label}' checked={checked} in p{}.",
            rep.para_idx
        );
    }
    Ok(())
}

pub fn cmd_review_stats(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let comments_count = if pkg.has_part("word/comments.xml") {
        let cxml = pkg
            .read_part_string("word/comments.xml")
            .map_err(|e| e.to_string())?;
        parse_comments(&cxml).map(|c| c.len()).unwrap_or(0)
    } else {
        0
    };

    #[derive(Serialize)]
    struct ReviewStatsOut {
        ins_count: usize,
        del_count: usize,
        max_id: u64,
        authors: Vec<String>,
        comments_count: usize,
    }

    let out = ReviewStatsOut {
        ins_count: idx.revision_stats.ins_count,
        del_count: idx.revision_stats.del_count,
        max_id: idx.revision_stats.max_id,
        authors: idx.revision_stats.authors,
        comments_count,
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Track Changes: {} <w:ins>, {} <w:del> (max_id={}) | Authors: {:?} | Comments: {}",
            out.ins_count, out.del_count, out.max_id, out.authors, out.comments_count
        );
    }
    Ok(())
}

pub fn cmd_review_accept_all(
    input: &Path,
    output: Option<&Path>,
    strip_comments: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let (accepted_xml, mut rep) = accept_all_revisions(&doc_xml, &idx).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &accepted_xml);

    if strip_comments {
        rep.comments_stripped = strip_comments_from_package(&mut pkg)?;
    }

    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if save_rep.is_some() { "[OK]" } else { "[DRY-RUN]" };
        println!(
            "{prefix} Accepted {} <w:ins>, removed {} <w:del>, {} prop changes, {} comment markers; hazards={}",
            rep.ins_unwrapped,
            rep.del_removed,
            rep.prop_changes_removed,
            rep.comments_stripped,
            rep.hazards.len()
        );
        for h in &rep.hazards {
            let p = h
                .para_idx
                .map(|i| format!("p{i}"))
                .unwrap_or_else(|| "doc".to_string());
            println!("  [{}] ({p}): {} | {}", h.code, h.message, h.snippet);
        }
        if let Some(sr) = save_rep {
            println!("  -> Written to {}", sr.destination.display());
        }
    }
    Ok(())
}

pub fn cmd_comments_strip(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let stripped = strip_comments_from_package(&mut pkg)?;
    if let Some(sr) = commit_package(&mut pkg, input, dest, false, commit)? {
        println!(
            "[OK] Stripped {stripped} comment marker(s) and cleaned comment parts -> {}",
            sr.destination.display()
        );
    } else {
        println!("[DRY-RUN] Would strip {stripped} comment marker(s).");
    }
    Ok(())
}
