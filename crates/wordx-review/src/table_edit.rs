use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, extract_para_style_template, inject_ppr_revision_marker,
    parse_table_structure,
};

use crate::edit::{EditOptions, EditReport, ParaSelector, edit_replace_text};
use crate::rich::compile_inline_xml;
use crate::{ReviewError, TrackChangeBuilder};

/// Replaces the text content of cell `(row_idx, col_idx)` in `table_idx`,
/// preserving `<w:tcPr>` borders/widths and the first paragraph's `<w:pPr>` + `<w:rPr>`.
/// Multi-line values (`\n`) produce one styled paragraph per line.
pub fn table_set_cell(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    text: &str,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    let row = rows.get(row_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "row index {row_idx} out of range (0..{}) in table {table_idx}",
            rows.len()
        ))
    })?;
    let cell = row.cells.get(col_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "col index {col_idx} out of range (0..{}) in table {table_idx} row {row_idx}",
            row.cells.len()
        ))
    })?;

    let tpl = if let Some(first_p) = cell.paragraph_spans.first() {
        extract_para_style_template(first_p.slice(doc_xml))
    } else {
        Default::default()
    };

    let date_iso = opts.resolved_date();
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.author,
            &date_iso,
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    let lines: Vec<&str> = text.split('\n').collect();
    let mut rebuilt_paras = String::new();
    for line in lines {
        let ppr = if let Some(tb_ref) = tb.as_mut() {
            let pid = tb_ref.alloc_id();
            inject_ppr_revision_marker(&tpl.p_pr_xml, "ins", pid, &opts.author, &date_iso)
        } else {
            tpl.p_pr_xml.clone()
        };
        let runs = if line.is_empty() {
            String::new()
        } else {
            compile_inline_xml(line, &tpl.run_style, opts.mode, tb.as_mut())?
        };
        rebuilt_paras.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
    }

    let mut patches = PatchSet::new();
    if let (Some(first_p), Some(last_p)) = (
        cell.paragraph_spans.first(),
        cell.paragraph_spans.last(),
    ) {
        patches.replace(
            ByteSpan {
                start: first_p.start,
                end: last_p.end,
            },
            rebuilt_paras,
        );
    } else if let Some(tc_pr_end) = cell.tc_pr_end {
        patches.insert_at(tc_pr_end, rebuilt_paras);
    } else {
        let tc_open_end = cell.span.start
            + cell
                .span
                .slice(doc_xml)
                .find('>')
                .map(|i| i + 1)
                .unwrap_or(6);
        patches.insert_at(tc_open_end, rebuilt_paras);
    }

    let updated = patches.apply(doc_xml)?;
    Ok((
        updated,
        EditReport {
            action: "table_set_cell".to_string(),
            para_idx: table_idx,
            replacements: 1,
            track_changes: opts.track_changes,
        },
    ))
}

/// Appends a new row to `table_idx` by cloning the last `<w:tr>`'s exact border,
/// width, and paragraph styles, replacing each cell's text with `cells`.
pub fn table_append_row(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    cells: &[String],
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    let last_row = rows
        .last()
        .ok_or_else(|| ReviewError::Edit(format!("table {table_idx} has 0 rows")))?;

    if cells.len() != last_row.cells.len() {
        return Err(ReviewError::Edit(format!(
            "expected {} cell value(s) for table {table_idx}, got {}",
            last_row.cells.len(),
            cells.len()
        )));
    }

    let mut row_xml = last_row.span.slice(doc_xml).to_string();
    let row_base = last_row.span.start;
    let date_iso = opts.resolved_date();
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.author,
            &date_iso,
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    // Build patches relative to `row_xml` using descending order via PatchSet.
    let mut row_patches = PatchSet::new();
    for (cell, val) in last_row.cells.iter().zip(cells.iter()) {
        let tpl = if let Some(first_p) = cell.paragraph_spans.first() {
            extract_para_style_template(first_p.slice(doc_xml))
        } else {
            Default::default()
        };

        let mut rebuilt_paras = String::new();
        for line in val.split('\n') {
            let ppr = if let Some(tb_ref) = tb.as_mut() {
                let pid = tb_ref.alloc_id();
                inject_ppr_revision_marker(&tpl.p_pr_xml, "ins", pid, &opts.author, &date_iso)
            } else {
                tpl.p_pr_xml.clone()
            };
            let runs = if line.is_empty() {
                String::new()
            } else {
                compile_inline_xml(line, &tpl.run_style, opts.mode, tb.as_mut())?
            };
            rebuilt_paras.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
        }

        if let (Some(first_p), Some(last_p)) =
            (cell.paragraph_spans.first(), cell.paragraph_spans.last())
        {
            row_patches.replace(
                ByteSpan {
                    start: first_p.start - row_base,
                    end: last_p.end - row_base,
                },
                rebuilt_paras,
            );
        } else if let Some(tc_pr_end) = cell.tc_pr_end {
            row_patches.insert_at(tc_pr_end - row_base, rebuilt_paras);
        }
    }

    row_xml = row_patches.apply(&row_xml)?;

    let mut doc_patches = PatchSet::new();
    doc_patches.insert_at(last_row.span.end, row_xml);
    let updated = doc_patches.apply(doc_xml)?;

    Ok((
        updated,
        EditReport {
            action: "table_append_row".to_string(),
            para_idx: table_idx,
            replacements: cells.len(),
            track_changes: opts.track_changes,
        },
    ))
}

/// Toggles a Unicode checkbox (`□` U+2610 / `☑` U+2611) immediately preceding
/// `label` in the matching paragraph.
pub fn toggle_checkbox(
    doc_xml: &str,
    index: &DocumentIndex,
    label: &str,
    checked: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let matches: Vec<usize> = index
        .paragraphs
        .iter()
        .filter(|p| {
            p.final_text.contains(label)
                && (p.final_text.contains('□') || p.final_text.contains('☑'))
        })
        .map(|p| p.index)
        .collect();

    if matches.is_empty() {
        return Err(ReviewError::Edit(format!(
            "no paragraph found containing both checkbox (□/☑) and label '{label}'"
        )));
    }
    if matches.len() > 1 {
        return Err(ReviewError::Edit(format!(
            "label '{label}' matched multiple checkbox paragraphs ({matches:?}); pass a more specific label"
        )));
    }

    let p_idx = matches[0];
    let text = &index.paragraphs[p_idx].final_text;
    let label_pos = text.find(label).unwrap();
    let before = &text[..label_pos];

    let target_box = if checked { '□' } else { '☑' };
    let new_box = if checked { '☑' } else { '□' };

    if let Some(box_pos) = before.rfind(target_box) {
        let snippet = &text[box_pos..label_pos + label.len()];
        let replaced = format!("{new_box}{}", &snippet[target_box.len_utf8()..]);
        let mut plain_opts = opts.clone();
        plain_opts.mode = crate::rich::RichMode::Plain;
        return edit_replace_text(
            doc_xml,
            index,
            &ParaSelector::Index(p_idx),
            snippet,
            &replaced,
            false,
            &plain_opts,
        );
    }

    // Already in desired state?
    if before.rfind(new_box).is_some() {
        return Ok((
            doc_xml.to_string(),
            EditReport {
                action: "checkbox".to_string(),
                para_idx: p_idx,
                replacements: 0,
                track_changes: opts.track_changes,
            },
        ));
    }

    Err(ReviewError::Edit(format!(
        "could not locate checkbox immediately preceding '{label}' in p{p_idx}"
    )))
}
