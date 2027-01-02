use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, OMML_NS_URI, PatchSet, RunBuilder, TableCellSpan, TableRowSpan,
    ensure_part_xmlns, escape_xml_attr, escape_xml_text, extract_editable_clusters_with_context,
    extract_para_style_template, inject_ppr_revision_marker, parse_table_structure,
    verify_well_formed_xml,
};

use crate::edit::{EditOptions, EditReport, ParaSelector, resolve_paragraph};
use crate::format::normalize_color;
use crate::layout::{
    find_body_section_slots, section_usable_width_twips_at_offset,
    section_usable_width_twips_for_table, section_usable_width_twips_for_table_with_index,
};
use crate::ooxml_props::{parse_raw_children, ppr_rank, upsert_ranked_child};
use crate::rich::compile_inline_xml;
use crate::track::{FormatTrackOptions, PropChangeKind, prop_children_changed};
use crate::{ReviewError, TrackChangeBuilder};

fn resolve_cell_by_logical_col(
    row: &TableRowSpan,
    logical_col: usize,
) -> Result<&TableCellSpan, usize> {
    let mut cur_col = 0usize;
    for cell in &row.cells {
        let span = cell.grid_span.max(1);
        if logical_col >= cur_col && logical_col < cur_col + span {
            return Ok(cell);
        }
        cur_col += span;
    }
    Err(cur_col)
}

fn build_cell_paragraphs_xml(
    doc_xml: &str,
    cell: &TableCellSpan,
    text: &str,
    opts: &EditOptions,
    date_iso: &str,
    mut tb: Option<&mut TrackChangeBuilder>,
) -> Result<String, ReviewError> {
    let tpl = if let Some(first_p) = cell.paragraph_spans.first() {
        extract_para_style_template(first_p.slice(doc_xml))
    } else {
        Default::default()
    };

    let mut rebuilt_paras = String::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        let ppr = if let Some(tb_ref) = tb.as_deref_mut() {
            let pid = tb_ref.alloc_id();
            inject_ppr_revision_marker(&tpl.p_pr_xml, "ins", pid, &opts.author, date_iso)
        } else {
            tpl.p_pr_xml.clone()
        };
        let runs = if line.is_empty() {
            String::new()
        } else {
            compile_inline_xml(line, &tpl.run_style, opts.mode, tb.as_deref_mut())?
        };
        rebuilt_paras.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
    }
    Ok(rebuilt_paras)
}

fn patch_cell_paragraphs_preserving_nested_tables(
    patches: &mut PatchSet,
    doc_xml: &str,
    cell: &TableCellSpan,
    offset_base: usize,
    rebuilt_paras: String,
    clear_non_leading: bool,
) {
    if cell.has_nested_table
        && let (Some(&first_nested), Some(&last_nested)) = (
            cell.nested_table_spans.first(),
            cell.nested_table_spans.last(),
        )
    {
        let mut lead_first: Option<&ByteSpan> = None;
        let mut lead_last: Option<&ByteSpan> = None;
        let mut trail_first: Option<&ByteSpan> = None;
        let mut trail_last: Option<&ByteSpan> = None;

        for p in &cell.paragraph_spans {
            if p.end <= first_nested.start {
                lead_first.get_or_insert(p);
                lead_last = Some(p);
            } else if p.start >= last_nested.end {
                trail_first.get_or_insert(p);
                trail_last = Some(p);
            } else if clear_non_leading {
                patches.delete(ByteSpan {
                    start: p.start - offset_base,
                    end: p.end - offset_base,
                });
            }
        }

        if let (Some(fp), Some(lp)) = (lead_first, lead_last) {
            patches.replace(
                ByteSpan {
                    start: fp.start - offset_base,
                    end: lp.end - offset_base,
                },
                rebuilt_paras,
            );
            if clear_non_leading {
                if let (Some(tfp), Some(tlp)) = (trail_first, trail_last) {
                    // Keep a trailing <w:p/> after the final nested <w:tbl> per ECMA-376 while
                    // clearing stale trailing paragraph text already absorbed into `rebuilt_paras`.
                    patches.replace(
                        ByteSpan {
                            start: tfp.start - offset_base,
                            end: tlp.end - offset_base,
                        },
                        "<w:p/>".to_string(),
                    );
                } else {
                    patches.insert_at(last_nested.end - offset_base, "<w:p/>".to_string());
                }
            }
        } else if let (Some(fp), Some(lp)) = (trail_first, trail_last) {
            patches.replace(
                ByteSpan {
                    start: fp.start - offset_base,
                    end: lp.end - offset_base,
                },
                rebuilt_paras,
            );
        } else {
            patches.insert_at(last_nested.end - offset_base, rebuilt_paras);
        }
        return;
    }

    if let (Some(first_p), Some(last_p)) =
        (cell.paragraph_spans.first(), cell.paragraph_spans.last())
    {
        patches.replace(
            ByteSpan {
                start: first_p.start - offset_base,
                end: last_p.end - offset_base,
            },
            rebuilt_paras,
        );
    } else if let Some(tc_pr_end) = cell.tc_pr_end {
        patches.insert_at(tc_pr_end - offset_base, rebuilt_paras);
    } else {
        let tc_open_end = cell.span.start
            + cell
                .span
                .slice(doc_xml)
                .find('>')
                .map(|i| i + 1)
                .unwrap_or(6);
        patches.insert_at(tc_open_end - offset_base, rebuilt_paras);
    }
}

fn build_cloned_row_xml_with_next_rev_id(
    doc_xml: &str,
    template_row: &TableRowSpan,
    cells: &[String],
    opts: &EditOptions,
    next_rev_id: &mut u64,
) -> Result<String, ReviewError> {
    let mut row_xml = template_row.span.slice(doc_xml).to_string();
    let row_base = template_row.span.start;
    let date_iso = opts.resolved_date();
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::from_next_id(
            &opts.author,
            &date_iso,
            *next_rev_id,
        ))
    } else {
        None
    };

    let mut row_patches = PatchSet::new();
    for (cell, val) in template_row.cells.iter().zip(cells.iter()) {
        let rebuilt_paras =
            build_cell_paragraphs_xml(doc_xml, cell, val, opts, &date_iso, tb.as_mut())?;

        if cell.has_nested_table {
            // Do not clone nested <w:tbl> into newly appended/inserted rows; replace cloned cell
            // body after <w:tcPr> cleanly while leaving template_row untouched in doc_xml.
            let tc_slice = cell.span.slice(doc_xml);
            let tc_open_end =
                cell.span.start + tc_slice.find('>').map(|i| i + 1).unwrap_or(tc_slice.len());
            let body_start = cell.tc_pr_end.unwrap_or(tc_open_end);
            let body_end = cell.span.end.saturating_sub("</w:tc>".len());
            if tc_slice.ends_with("</w:tc>") && body_start <= body_end {
                row_patches.replace(
                    ByteSpan {
                        start: body_start - row_base,
                        end: body_end - row_base,
                    },
                    rebuilt_paras,
                );
            } else {
                patch_cell_paragraphs_preserving_nested_tables(
                    &mut row_patches,
                    doc_xml,
                    cell,
                    row_base,
                    rebuilt_paras,
                    false,
                );
            }
        } else {
            patch_cell_paragraphs_preserving_nested_tables(
                &mut row_patches,
                doc_xml,
                cell,
                row_base,
                rebuilt_paras,
                false,
            );
        }
    }

    row_xml = row_patches.apply(&row_xml)?;
    let tr_marker = if let Some(mut tb_inst) = tb {
        let row_ins_id = tb_inst.alloc_id();
        *next_rev_id = tb_inst.next_id();
        Some(("ins", row_ins_id, opts.author.as_str(), date_iso.as_str()))
    } else {
        None
    };
    if let Some((sp, repl)) = plan_tr_pr_marker_patch(&row_xml, 0, tr_marker)? {
        let mut tr_patches = PatchSet::new();
        tr_patches.replace(sp, repl);
        row_xml = tr_patches.apply(&row_xml)?;
    }
    Ok(row_xml)
}

fn build_cloned_row_xml(
    doc_xml: &str,
    template_row: &TableRowSpan,
    cells: &[String],
    opts: &EditOptions,
    max_rev_id: u64,
) -> Result<String, ReviewError> {
    let mut next_rev_id = max_rev_id.saturating_add(1);
    build_cloned_row_xml_with_next_rev_id(doc_xml, template_row, cells, opts, &mut next_rev_id)
}

fn find_row_tr_pr_span(row_xml: &str) -> Result<(usize, Option<ByteSpan>), ReviewError> {
    let mut reader = Reader::from_str(row_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut tr_open_end = 0usize;
    let mut tr_pr_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if depth == 1 && e.name().as_ref() == "w:tr" {
                    tr_open_end = ev_end;
                } else if depth == 2 && e.name().as_ref() == "w:trPr" && tr_pr_start.is_none() {
                    tr_pr_start = Some(ev_start);
                }
            }
            Event::Empty(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:trPr" && tr_pr_start.is_none() {
                    return Ok((
                        tr_open_end,
                        Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        }),
                    ));
                }
            }
            Event::End(ref e) => {
                if depth == 2
                    && e.name().as_ref() == "w:trPr"
                    && let Some(s) = tr_pr_start
                {
                    return Ok((
                        tr_open_end,
                        Some(ByteSpan {
                            start: s,
                            end: ev_end,
                        }),
                    ));
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok((tr_open_end, None))
}

fn plan_tr_pr_marker_patch(
    row_xml: &str,
    base_offset: usize,
    marker: Option<(&str, u64, &str, &str)>,
) -> Result<Option<(ByteSpan, String)>, ReviewError> {
    let (tr_open_end, tr_pr_span) = find_row_tr_pr_span(row_xml)?;
    let mut children = if let Some(sp) = tr_pr_span {
        parse_raw_children(sp.slice(row_xml))?.1
    } else {
        Vec::new()
    };

    let had_stale = children.iter().any(|(n, _)| n == "w:ins" || n == "w:del");
    if marker.is_none() && !had_stale {
        return Ok(None);
    }

    children.retain(|(n, _)| n != "w:ins" && n != "w:del");
    if let Some((tag, id, author, date_iso)) = marker {
        let marker_name = format!("w:{tag}");
        let marker_xml = format!(
            "<{marker_name} w:id=\"{id}\" w:author=\"{}\" w:date=\"{}\"/>",
            escape_xml_attr(author),
            escape_xml_attr(date_iso)
        );
        upsert_ranked_child(&mut children, &marker_name, marker_xml, tr_pr_child_rank);
    }

    let rendered = render_pr_container("w:trPr", &children);
    let span = if let Some(sp) = tr_pr_span {
        ByteSpan {
            start: base_offset + sp.start,
            end: base_offset + sp.end,
        }
    } else {
        ByteSpan {
            start: base_offset + tr_open_end,
            end: base_offset + tr_open_end,
        }
    };
    Ok(Some((span, rendered)))
}

/// Appends cell replacement patches for logical cell `(row_idx, col_idx)` in
/// `table_idx` into `patches` and advances `next_rev_id` without immediately
/// applying `patches` to `doc_xml`.
///
/// Returns `(report, needs_math_ns)`.
#[allow(clippy::too_many_arguments)]
pub fn table_set_cell_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    text: &str,
    opts: &EditOptions,
    patches: &mut PatchSet,
    next_rev_id: &mut u64,
) -> Result<(EditReport, bool), ReviewError> {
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
    let cell = resolve_cell_by_logical_col(row, col_idx).map_err(|total_cols| {
        ReviewError::Edit(format!(
            "logical col index {col_idx} out of range (0..{total_cols}) in table {table_idx} row {row_idx}"
        ))
    })?;

    let date_iso = opts.resolved_date();
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::from_next_id(
            &opts.author,
            &date_iso,
            *next_rev_id,
        ))
    } else {
        None
    };

    let rebuilt_paras =
        build_cell_paragraphs_xml(doc_xml, cell, text, opts, &date_iso, tb.as_mut())?;
    let needs_math_ns = rebuilt_paras.contains("<m:") || !index.math_spans.is_empty();

    if let Some(tb) = tb {
        *next_rev_id = tb.next_id();
    }

    patch_cell_paragraphs_preserving_nested_tables(patches, doc_xml, cell, 0, rebuilt_paras, false);

    Ok((
        EditReport {
            action: "table_set_cell".to_string(),
            para_idx: table_idx,
            replacements: 1,
            track_changes: opts.track_changes,
        },
        needs_math_ns,
    ))
}

/// Replaces the text content of logical cell `(row_idx, col_idx)` in `table_idx`,
/// resolving `col_idx` with `<w:gridSpan>` awareness while preserving `<w:tcPr>` borders/widths
/// and the first paragraph's `<w:pPr>` + `<w:rPr>`. Multi-line values (`\n`) produce one styled
/// paragraph per line.
pub fn table_set_cell(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    text: &str,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let mut patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let (rep, needs_math_ns) = table_set_cell_into_patches(
        doc_xml,
        index,
        table_idx,
        row_idx,
        col_idx,
        text,
        opts,
        &mut patches,
        &mut next_rev_id,
    )?;

    let mut updated = patches.apply(doc_xml)?;
    if needs_math_ns || updated.contains("<m:") {
        updated = ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI)?;
    }
    Ok((updated, rep))
}

/// Appends a new row patch for `table_idx` into `patches` and advances `next_rev_id`
/// without reparsing or immediately patching `doc_xml`.
///
/// Returns `(report, needs_math_ns)`.
pub fn table_append_row_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    cells: &[String],
    opts: &EditOptions,
    patches: &mut PatchSet,
    next_rev_id: &mut u64,
) -> Result<(EditReport, bool), ReviewError> {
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

    let row_xml =
        build_cloned_row_xml_with_next_rev_id(doc_xml, last_row, cells, opts, next_rev_id)?;
    let needs_math_ns = row_xml.contains("<m:");
    patches.insert_at(last_row.span.end, row_xml);

    Ok((
        EditReport {
            action: "table_append_row".to_string(),
            para_idx: table_idx,
            replacements: cells.len(),
            track_changes: opts.track_changes,
        },
        needs_math_ns,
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
    let mut doc_patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let (rep, needs_math_ns) = table_append_row_into_patches(
        doc_xml,
        index,
        table_idx,
        cells,
        opts,
        &mut doc_patches,
        &mut next_rev_id,
    )?;
    let mut updated = doc_patches.apply(doc_xml)?;
    if needs_math_ns || updated.contains("<m:") {
        updated = ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI)?;
    }

    Ok((updated, rep))
}

/// Inserts a new row before `before_row` (or at the end when `before_row == rows.len()`)
/// by cloning the target row's border, width, and paragraph styles.
pub fn table_insert_row(
    doc_xml: &str,
    table_idx: usize,
    before_row: usize,
    cells: &[String],
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    if rows.is_empty() {
        return Err(ReviewError::Edit(format!("table {table_idx} has 0 rows")));
    }
    if before_row > rows.len() {
        return Err(ReviewError::Edit(format!(
            "before_row {before_row} out of range (0..={}) in table {table_idx}",
            rows.len()
        )));
    }

    let (template_row, insert_offset) = if before_row < rows.len() {
        (&rows[before_row], rows[before_row].span.start)
    } else if let Some(last) = rows.last() {
        (last, last.span.end)
    } else {
        return Err(ReviewError::Edit(format!("table {table_idx} has 0 rows")));
    };

    if cells.len() != template_row.cells.len() {
        return Err(ReviewError::Edit(format!(
            "expected {} cell value(s) for table {table_idx} row template, got {}",
            template_row.cells.len(),
            cells.len()
        )));
    }

    let row_xml = build_cloned_row_xml(
        doc_xml,
        template_row,
        cells,
        opts,
        index.revision_stats.max_id,
    )?;

    let mut patches = PatchSet::new();
    patches.insert_at(insert_offset, row_xml);
    let mut updated = patches.apply(doc_xml)?;
    if updated.contains("<m:") {
        updated = ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI)?;
    }

    Ok((
        updated,
        EditReport {
            action: "table_insert_row".to_string(),
            para_idx: table_idx,
            replacements: cells.len(),
            track_changes: opts.track_changes,
        },
    ))
}

/// Deletes row `row_idx` from `table_idx` using a surgical byte-span patch.
/// Refuses deletion if live citations exist inside the row (`allow_citation_delete = false`).
pub fn table_delete_row(
    doc_xml: &str,
    table_idx: usize,
    row_idx: usize,
) -> Result<(String, EditReport), ReviewError> {
    table_delete_row_with_opts(doc_xml, table_idx, row_idx, false)
}

/// Deletes row `row_idx` from `table_idx` with explicit `allow_citation_delete` guard.
pub fn table_delete_row_with_opts(
    doc_xml: &str,
    table_idx: usize,
    row_idx: usize,
    allow_citation_delete: bool,
) -> Result<(String, EditReport), ReviewError> {
    let opts = EditOptions {
        allow_citation_delete,
        ..Default::default()
    };
    table_delete_row_tracked(doc_xml, table_idx, row_idx, &opts)
}

/// Deletes row `row_idx` from `table_idx`, or marks the row and its cell text as
/// Track Changes (`<w:trPr><w:del .../></w:trPr>` + `<w:del><w:r>...<w:delText>`)
/// when `opts.track_changes` is `true`, while preserving `<w:pPr>`, `<w:tcPr>`, and `<m:oMath>`.
pub fn table_delete_row_tracked(
    doc_xml: &str,
    table_idx: usize,
    row_idx: usize,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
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

    if !opts.allow_citation_delete {
        let cites = wordx_cite::detect_citations(doc_xml, &index);
        if cites
            .iter()
            .any(|c| c.span.start >= row.span.start && c.span.end <= row.span.end)
        {
            return Err(ReviewError::Edit(format!(
                "refusing to delete row {row_idx} of table {table_idx} because it contains managed citation fields (pass --allow-citation-delete to override)"
            )));
        }
    }

    let mut patches = PatchSet::new();
    if !opts.track_changes && rows.len() <= 1 {
        return Err(ReviewError::Edit(format!(
            "refusing to delete the only remaining row ({row_idx}) of table {table_idx} without track changes: an empty <w:tbl> with 0 <w:tr> rows is invalid OOXML"
        )));
    }
    if !opts.track_changes {
        patches.delete(row.span);
        let updated = patches.apply(doc_xml)?;
        return Ok((
            updated,
            EditReport {
                action: "table_delete_row".to_string(),
                para_idx: table_idx,
                replacements: 1,
                track_changes: false,
            },
        ));
    }

    let date_iso = opts.resolved_date();
    let mut tb = TrackChangeBuilder::new(&opts.author, &date_iso, index.revision_stats.max_id);
    let row_del_id = tb.alloc_id();
    if let Some((sp, repl)) = plan_tr_pr_marker_patch(
        row.span.slice(doc_xml),
        row.span.start,
        Some(("del", row_del_id, &opts.author, &date_iso)),
    )? {
        patches.replace(sp, repl);
    }

    for cell in &row.cells {
        for para_span in &cell.paragraph_spans {
            let clusters = extract_editable_clusters_with_context(
                doc_xml,
                *para_span,
                false,
                index.incoming_complex_fields(para_span.start),
            )?;
            for cluster in &clusters {
                crate::track::patch_cluster_deletion(cluster, &mut patches, &mut tb)?;
            }
        }
    }

    let updated = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated)?;

    Ok((
        updated,
        EditReport {
            action: "table_delete_row".to_string(),
            para_idx: table_idx,
            replacements: 1,
            track_changes: true,
        },
    ))
}

fn is_empty_dummy_cell_para(para_xml: &str) -> bool {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut ppr_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return true,
            Ok(Event::Start(ref e)) => {
                depth += 1;
                let local = e.local_name();
                let lb = local.as_ref();
                if ppr_depth == 0 && depth == 2 && lb == "pPr" {
                    ppr_depth = depth;
                    continue;
                }
                if ppr_depth > 0 {
                    continue;
                }
                if matches!(
                    lb,
                    "delText"
                        | "instrText"
                        | "oMath"
                        | "oMathPara"
                        | "drawing"
                        | "pict"
                        | "object"
                        | "sym"
                        | "noBreakHyphen"
                        | "fldChar"
                        | "fldSimple"
                        | "hyperlink"
                        | "sdt"
                        | "commentRangeStart"
                        | "commentRangeEnd"
                        | "commentReference"
                        | "bookmarkStart"
                        | "bookmarkEnd"
                        | "footnoteReference"
                        | "endnoteReference"
                ) {
                    return false;
                }
            }
            Ok(Event::Empty(ref e)) => {
                if ppr_depth > 0 {
                    continue;
                }
                let local = e.local_name();
                if matches!(
                    local.as_ref(),
                    "br" | "cr"
                        | "tab"
                        | "sym"
                        | "noBreakHyphen"
                        | "drawing"
                        | "pict"
                        | "object"
                        | "fldChar"
                        | "fldSimple"
                        | "commentRangeStart"
                        | "commentRangeEnd"
                        | "commentReference"
                        | "bookmarkStart"
                        | "bookmarkEnd"
                        | "footnoteReference"
                        | "endnoteReference"
                ) {
                    return false;
                }
            }
            Ok(Event::Text(ref e)) => {
                if ppr_depth == 0 && !e.xml10_content().is_empty() {
                    return false;
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if ppr_depth == 0
                    && !wordx_span::decode_general_ref(e).map_or(true, |t| t.is_empty())
                {
                    return false;
                }
            }
            Ok(Event::End(ref e)) => {
                if ppr_depth == depth && e.local_name().as_ref() == "pPr" {
                    ppr_depth = 0;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
}

/// Converts `table_idx` (`<w:tbl>...</w:tbl>`) in-place into top-level `<w:p>` body
/// paragraphs in row-by-row reading order (supporting nested tables and stripping trailing
/// empty dummy cell paragraphs while preserving `<w:pPr>`, `<w:ins>`/`<w:del>`,
/// `<w:commentRangeStart/End>`, citations, and `<m:oMath>`).
pub fn table_convert_to_text(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
) -> Result<(String, usize), ReviewError> {
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let tbl_xml = tbl.span.slice(doc_xml);
    let mut reader = Reader::from_str(tbl_xml);
    reader.config_mut().trim_text(false);

    // Each stack entry belongs to an active <w:tc>: Vec<(item_xml, is_trailing_dummy_para)>
    let mut tc_stack: Vec<Vec<(String, bool)>> = Vec::new();
    let mut top_level_items: Vec<String> = Vec::new();

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut pr_depth = 0usize;
    let mut active_para: Option<(usize, usize)> = None; // (start_offset, depth)

    let is_structural_marker = |qname: &str| -> bool {
        matches!(
            qname,
            "w:commentRangeStart" | "w:commentRangeEnd" | "w:bookmarkStart" | "w:bookmarkEnd"
        )
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if active_para.is_some() {
                    continue;
                }
                if pr_depth > 0 {
                    continue;
                }
                match qname {
                    "w:tblPr" | "w:tblGrid" | "w:trPr" | "w:tcPr" => {
                        pr_depth = depth;
                    }
                    "w:tc" => {
                        tc_stack.push(Vec::new());
                    }
                    "w:p" if !tc_stack.is_empty() => {
                        active_para = Some((ev_start, depth));
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || pr_depth > 0 {
                    continue;
                }
                if active_para.is_some() {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "w:p" && !tc_stack.is_empty() {
                    let p_xml = tbl_xml[ev_start..ev_end].to_string();
                    if let Some(cur_tc) = tc_stack.last_mut() {
                        cur_tc.push((p_xml, true));
                    }
                } else if is_structural_marker(qname) {
                    let marker_xml = tbl_xml[ev_start..ev_end].to_string();
                    if let Some(cur_tc) = tc_stack.last_mut() {
                        cur_tc.push((marker_xml, false));
                    } else {
                        top_level_items.push(marker_xml);
                    }
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                let qname = qn.as_ref();

                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if let Some((p_start, p_depth)) = active_para {
                    if closing_depth == p_depth && qname == "w:p" {
                        let p_xml = tbl_xml[p_start..ev_end].to_string();
                        let is_dummy = is_empty_dummy_cell_para(&p_xml);
                        if let Some(cur_tc) = tc_stack.last_mut() {
                            cur_tc.push((p_xml, is_dummy));
                        }
                        active_para = None;
                    }
                    continue;
                }
                if pr_depth > 0 {
                    if closing_depth == pr_depth
                        && matches!(qname, "w:tblPr" | "w:tblGrid" | "w:trPr" | "w:tcPr")
                    {
                        pr_depth = 0;
                    }
                    continue;
                }
                if qname == "w:tc"
                    && let Some(mut items) = tc_stack.pop()
                {
                    while items.last().is_some_and(|(_, is_dummy)| *is_dummy) {
                        items.pop();
                    }
                    if let Some(parent_tc) = tc_stack.last_mut() {
                        for (xml_item, _) in items {
                            parent_tc.push((xml_item, false));
                        }
                    } else {
                        for (xml_item, _) in items {
                            top_level_items.push(xml_item);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let para_count = top_level_items
        .iter()
        .filter(|s| s.starts_with("<w:p"))
        .count();
    let replacement: String = top_level_items.concat();
    let mut patches = PatchSet::new();
    patches.replace(tbl.span, replacement);
    let updated = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated)?;
    Ok((updated, para_count))
}

/// Built-in table border presets (`three-line`, `apa`, `ieee`, `grid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TablePreset {
    ThreeLine,
    Apa,
    Ieee,
    Grid,
}

impl TablePreset {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "three-line" | "three_line" | "threeline" | "academic" => Ok(Self::ThreeLine),
            "apa" => Ok(Self::Apa),
            "ieee" => Ok(Self::Ieee),
            "grid" => Ok(Self::Grid),
            other => Err(ReviewError::Edit(format!(
                "unsupported table style preset '{other}' (expected three-line, apa, ieee, or grid)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThreeLine => "three-line",
            Self::Apa => "apa",
            Self::Ieee => "ieee",
            Self::Grid => "grid",
        }
    }
}

const THREE_LINE_TBL_BORDERS: &str = concat!(
    "<w:tblBorders>",
    r#"<w:top w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
    r#"<w:left w:val="none"/>"#,
    r#"<w:bottom w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
    r#"<w:right w:val="none"/>"#,
    r#"<w:insideH w:val="none"/>"#,
    r#"<w:insideV w:val="none"/>"#,
    "</w:tblBorders>",
);

const APA_TBL_BORDERS: &str = concat!(
    "<w:tblBorders>",
    r#"<w:top w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
    r#"<w:left w:val="none"/>"#,
    r#"<w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
    r#"<w:right w:val="none"/>"#,
    r#"<w:insideH w:val="none"/>"#,
    r#"<w:insideV w:val="none"/>"#,
    "</w:tblBorders>",
);

const IEEE_TBL_BORDERS: &str = concat!(
    "<w:tblBorders>",
    r#"<w:top w:val="double" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:left w:val="none"/>"#,
    r#"<w:bottom w:val="double" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:right w:val="none"/>"#,
    r#"<w:insideH w:val="none"/>"#,
    r#"<w:insideV w:val="none"/>"#,
    "</w:tblBorders>",
);

const GRID_TBL_BORDERS: &str = concat!(
    "<w:tblBorders>",
    r#"<w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:insideH w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:insideV w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    "</w:tblBorders>",
);

const GRID_TC_BORDERS: &str = concat!(
    "<w:tcBorders>",
    r#"<w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    r#"<w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
    "</w:tcBorders>",
);

fn preset_tbl_borders(preset: TablePreset) -> &'static str {
    match preset {
        TablePreset::ThreeLine => THREE_LINE_TBL_BORDERS,
        TablePreset::Apa => APA_TBL_BORDERS,
        TablePreset::Ieee => IEEE_TBL_BORDERS,
        TablePreset::Grid => GRID_TBL_BORDERS,
    }
}

fn preset_cell_borders_xml(
    preset: TablePreset,
    row_idx: usize,
    total_rows: usize,
    has_existing_tc_borders: bool,
) -> Option<String> {
    if preset == TablePreset::Grid {
        return has_existing_tc_borders.then(|| GRID_TC_BORDERS.to_string());
    }

    let (top_rule, hdr_bottom_rule, bottom_rule) = match preset {
        TablePreset::ThreeLine => (
            r#"<w:top w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
            r#"<w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
            r#"<w:bottom w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
        ),
        TablePreset::Apa => (
            r#"<w:top w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
            r#"<w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
            r#"<w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
        ),
        TablePreset::Ieee => (
            r#"<w:top w:val="double" w:sz="4" w:space="0" w:color="auto"/>"#,
            r#"<w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#,
            r#"<w:bottom w:val="double" w:sz="4" w:space="0" w:color="auto"/>"#,
        ),
        TablePreset::Grid => unreachable!(),
    };

    let is_first = row_idx == 0;
    let is_last = total_rows > 1 && row_idx + 1 == total_rows;
    let none_left = r#"<w:left w:val="none"/>"#;
    let none_right = r#"<w:right w:val="none"/>"#;
    let none_top = r#"<w:top w:val="none"/>"#;
    let none_bottom = r#"<w:bottom w:val="none"/>"#;

    if is_first && total_rows == 1 {
        Some(format!(
            "<w:tcBorders>{top_rule}{none_left}{bottom_rule}{none_right}</w:tcBorders>"
        ))
    } else if is_first {
        Some(format!(
            "<w:tcBorders>{top_rule}{none_left}{hdr_bottom_rule}{none_right}</w:tcBorders>"
        ))
    } else if is_last {
        if row_idx == 1 {
            Some(format!(
                "<w:tcBorders>{none_left}{bottom_rule}{none_right}</w:tcBorders>"
            ))
        } else {
            Some(format!(
                "<w:tcBorders>{none_top}{none_left}{bottom_rule}{none_right}</w:tcBorders>"
            ))
        }
    } else if has_existing_tc_borders {
        if row_idx == 1 {
            Some(format!(
                "<w:tcBorders>{none_left}{none_bottom}{none_right}</w:tcBorders>"
            ))
        } else {
            Some(format!(
                "<w:tcBorders>{none_top}{none_left}{none_bottom}{none_right}</w:tcBorders>"
            ))
        }
    } else {
        None
    }
}

struct PrContainerSpan {
    open_tag: ByteSpan,
    full_span: ByteSpan,
    is_empty: bool,
    existing_borders: Option<ByteSpan>,
    insert_before_child: Option<usize>,
    close_start: Option<usize>,
}

impl PrContainerSpan {
    fn new(open_tag: ByteSpan, is_empty: bool) -> Self {
        Self {
            open_tag,
            full_span: open_tag,
            is_empty,
            existing_borders: None,
            insert_before_child: None,
            close_start: None,
        }
    }
}

struct CellBorderSlot {
    row_idx: usize,
    tc_open_end: usize,
    tc_pr: Option<PrContainerSpan>,
}

fn is_post_tc_borders_child(name: &str) -> bool {
    matches!(
        name,
        "w:shd"
            | "w:noWrap"
            | "w:tcMar"
            | "w:textDirection"
            | "w:tcFitText"
            | "w:vAlign"
            | "w:hideMark"
            | "w:headers"
            | "w:cellIns"
            | "w:cellDel"
            | "w:cellMerge"
            | "w:tcPrChange"
    )
}

fn patch_borders_container(
    xml: &str,
    patches: &mut PatchSet,
    container: Option<&PrContainerSpan>,
    fallback_insert_offset: usize,
    tag_name: &str,
    borders_xml: &str,
) {
    match container {
        Some(pr) => {
            if let Some(existing) = pr.existing_borders {
                patches.replace(existing, borders_xml);
            } else if pr.is_empty {
                let open_str = pr.open_tag.slice(xml);
                let prefix = open_str
                    .strip_suffix("/>")
                    .map(str::trim_end)
                    .unwrap_or(open_str);
                patches.replace(pr.full_span, format!("{prefix}>{borders_xml}</{tag_name}>"));
            } else if let Some(offset) = pr.insert_before_child.or(pr.close_start) {
                patches.insert_at(offset, borders_xml);
            }
        }
        None => {
            patches.insert_at(
                fallback_insert_offset,
                format!("<{tag_name}>{borders_xml}</{tag_name}>"),
            );
        }
    }
}

/// Applies an academic three-line table style to `table_idx` (enabling `tblHeader`
/// on row 0 and `cantSplit` on all rows by default).
pub fn table_style_three_line(
    doc_xml: &str,
    table_idx: usize,
) -> Result<(String, EditReport), ReviewError> {
    table_style_preset(doc_xml, table_idx, TablePreset::ThreeLine, true, true)
}

/// Applies an academic three-line table style to `table_idx` with explicit control over
/// repeating header row 0 (`w:tblHeader`) and row-break protection (`w:cantSplit`).
pub fn table_style_three_line_with_opts(
    doc_xml: &str,
    table_idx: usize,
    repeat_header: bool,
    cant_split: bool,
) -> Result<(String, EditReport), ReviewError> {
    table_style_preset(
        doc_xml,
        table_idx,
        TablePreset::ThreeLine,
        repeat_header,
        cant_split,
    )
}

/// Applies a parameterized table border preset (`three-line`, `apa`, `ieee`, or `grid`)
/// to `table_idx` with explicit control over repeating header row 0 (`w:tblHeader`) and
/// row-break protection (`w:cantSplit`). Preserves existing table/cell widths, spans, and
/// all cell contents via `PatchSet`.
struct TablePrSlots {
    tbl_open_end: Option<usize>,
    tbl_pr_span: Option<ByteSpan>,
    tbl_grid_span: Option<ByteSpan>,
    row_pr_slots: Vec<(usize, usize, Option<ByteSpan>)>,
    cell_slots: Vec<CellBorderSlot>,
}

fn scan_table_pr_slots(
    doc_xml: &str,
    tbl_span: ByteSpan,
    include_cells: bool,
) -> Result<TablePrSlots, ReviewError> {
    let base = tbl_span.start;
    let tbl_xml = tbl_span.slice(doc_xml);
    let mut reader = Reader::from_str(tbl_xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth = 0usize;
    let mut tbl_depth = 0usize;
    let mut tbl_open_end: Option<usize> = None;
    let mut tbl_pr_span: Option<ByteSpan> = None;
    let mut tbl_pr_start = 0usize;
    let mut in_tbl_pr = false;
    let mut tbl_pr_change_depth = 0usize;
    let mut tbl_grid_span: Option<ByteSpan> = None;
    let mut tbl_grid_start = 0usize;
    let mut in_tbl_grid = false;
    let mut tbl_grid_change_depth = 0usize;

    let mut cur_row_idx: Option<usize> = None;
    let mut next_row_idx = 0usize;
    let mut cur_tr_open_end: Option<usize> = None;
    let mut cur_tr_pr_span: Option<ByteSpan> = None;
    let mut cur_tr_pr_start = 0usize;
    let mut in_tr_pr = false;
    let mut tr_pr_change_depth = 0usize;
    let mut row_pr_slots: Vec<(usize, usize, Option<ByteSpan>)> = Vec::new();

    let mut in_tc = false;
    let mut cur_cell: Option<CellBorderSlot> = None;
    let mut in_tc_pr = false;
    let mut tc_pr_change_depth = 0usize;
    let mut in_tc_borders = false;
    let mut tc_borders_start = 0usize;
    let mut cell_slots: Vec<CellBorderSlot> = Vec::new();
    let mut para_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:tbl" {
                    tbl_depth += 1;
                    if tbl_depth == 1 && tbl_open_end.is_none() {
                        tbl_open_end = Some(base + ev_end);
                    }
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match qname {
                    "w:p" if in_tc => {
                        para_depth += 1;
                    }
                    "w:tblPr"
                        if tbl_pr_span.is_none()
                            && cur_row_idx.is_none()
                            && !in_tbl_pr
                            && tbl_pr_change_depth == 0 =>
                    {
                        in_tbl_pr = true;
                        tbl_pr_start = base + ev_start;
                    }
                    "w:tblPrChange" if in_tbl_pr => {
                        tbl_pr_change_depth += 1;
                    }
                    "w:tblGrid"
                        if tbl_grid_span.is_none()
                            && cur_row_idx.is_none()
                            && !in_tbl_pr
                            && tbl_pr_change_depth == 0
                            && !in_tbl_grid =>
                    {
                        in_tbl_grid = true;
                        tbl_grid_change_depth = 0;
                        tbl_grid_start = base + ev_start;
                    }
                    "w:tblGridChange" if in_tbl_grid => {
                        tbl_grid_change_depth += 1;
                    }
                    "w:tr" if cur_row_idx.is_none() && tbl_pr_change_depth == 0 => {
                        cur_row_idx = Some(next_row_idx);
                        next_row_idx += 1;
                        cur_tr_open_end = Some(base + ev_end);
                        cur_tr_pr_span = None;
                        in_tr_pr = false;
                        tr_pr_change_depth = 0;
                        in_tc = false;
                        para_depth = 0;
                    }
                    "w:trPr"
                        if cur_row_idx.is_some()
                            && !in_tc
                            && cur_tr_pr_span.is_none()
                            && !in_tr_pr
                            && tr_pr_change_depth == 0 =>
                    {
                        in_tr_pr = true;
                        cur_tr_pr_start = base + ev_start;
                    }
                    "w:trPrChange" if in_tr_pr => {
                        tr_pr_change_depth += 1;
                    }
                    "w:tc" if cur_row_idx.is_some() && !in_tc && tr_pr_change_depth == 0 => {
                        in_tc = true;
                        in_tc_pr = false;
                        tc_pr_change_depth = 0;
                        in_tc_borders = false;
                        para_depth = 0;
                        if include_cells && let Some(row_idx) = cur_row_idx {
                            cur_cell = Some(CellBorderSlot {
                                row_idx,
                                tc_open_end: base + ev_end,
                                tc_pr: None,
                            });
                        }
                    }
                    "w:tcPr"
                        if include_cells
                            && in_tc
                            && para_depth == 0
                            && !in_tc_pr
                            && tc_pr_change_depth == 0 =>
                    {
                        if let Some(ref mut cell) = cur_cell
                            && cell.tc_pr.is_none()
                        {
                            in_tc_pr = true;
                            cell.tc_pr = Some(PrContainerSpan::new(
                                ByteSpan {
                                    start: base + ev_start,
                                    end: base + ev_end,
                                },
                                false,
                            ));
                        }
                    }
                    "w:tcPrChange" if include_cells && in_tc_pr => {
                        if tc_pr_change_depth == 0
                            && !in_tc_borders
                            && let Some(ref mut cell) = cur_cell
                            && let Some(ref mut pr) = cell.tc_pr
                            && pr.insert_before_child.is_none()
                        {
                            pr.insert_before_child = Some(base + ev_start);
                        }
                        tc_pr_change_depth += 1;
                    }
                    "w:tcBorders" if include_cells && in_tc_pr && tc_pr_change_depth == 0 => {
                        in_tc_borders = true;
                        tc_borders_start = base + ev_start;
                    }
                    _ if include_cells && in_tc_pr && !in_tc_borders && tc_pr_change_depth == 0 => {
                        if let Some(ref mut cell) = cur_cell
                            && let Some(ref mut pr) = cell.tc_pr
                            && pr.insert_before_child.is_none()
                            && is_post_tc_borders_child(qname)
                        {
                            pr.insert_before_child = Some(base + ev_start);
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || tbl_depth != 1 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                match qname {
                    "w:tblPr"
                        if tbl_pr_span.is_none()
                            && cur_row_idx.is_none()
                            && !in_tbl_pr
                            && tbl_pr_change_depth == 0 =>
                    {
                        tbl_pr_span = Some(ByteSpan {
                            start: base + ev_start,
                            end: base + ev_end,
                        });
                    }
                    "w:tblGrid"
                        if tbl_grid_span.is_none()
                            && cur_row_idx.is_none()
                            && !in_tbl_pr
                            && tbl_pr_change_depth == 0
                            && !in_tbl_grid =>
                    {
                        tbl_grid_span = Some(ByteSpan {
                            start: base + ev_start,
                            end: base + ev_end,
                        });
                    }
                    "w:trPr"
                        if cur_row_idx.is_some()
                            && !in_tc
                            && cur_tr_pr_span.is_none()
                            && !in_tr_pr
                            && tr_pr_change_depth == 0 =>
                    {
                        cur_tr_pr_span = Some(ByteSpan {
                            start: base + ev_start,
                            end: base + ev_end,
                        });
                    }
                    "w:tcPr"
                        if include_cells
                            && in_tc
                            && para_depth == 0
                            && !in_tc_pr
                            && tc_pr_change_depth == 0 =>
                    {
                        if let Some(ref mut cell) = cur_cell
                            && cell.tc_pr.is_none()
                        {
                            cell.tc_pr = Some(PrContainerSpan::new(
                                ByteSpan {
                                    start: base + ev_start,
                                    end: base + ev_end,
                                },
                                true,
                            ));
                        }
                    }
                    "w:tcBorders" if include_cells && in_tc_pr && tc_pr_change_depth == 0 => {
                        if let Some(ref mut cell) = cur_cell
                            && let Some(ref mut pr) = cell.tc_pr
                        {
                            pr.existing_borders = Some(ByteSpan {
                                start: base + ev_start,
                                end: base + ev_end,
                            });
                        }
                    }
                    _ if include_cells && in_tc_pr && !in_tc_borders && tc_pr_change_depth == 0 => {
                        if let Some(ref mut cell) = cur_cell
                            && let Some(ref mut pr) = cell.tc_pr
                            && pr.insert_before_child.is_none()
                            && is_post_tc_borders_child(qname)
                        {
                            pr.insert_before_child = Some(base + ev_start);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:tbl" {
                    tbl_depth = tbl_depth.saturating_sub(1);
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match qname {
                    "w:p" if in_tc => {
                        para_depth = para_depth.saturating_sub(1);
                    }
                    "w:tblPrChange" if in_tbl_pr => {
                        tbl_pr_change_depth = tbl_pr_change_depth.saturating_sub(1);
                    }
                    "w:tblPr" if in_tbl_pr && tbl_pr_change_depth == 0 => {
                        in_tbl_pr = false;
                        tbl_pr_span = Some(ByteSpan {
                            start: tbl_pr_start,
                            end: base + ev_end,
                        });
                    }
                    "w:tblGridChange" if in_tbl_grid => {
                        tbl_grid_change_depth = tbl_grid_change_depth.saturating_sub(1);
                    }
                    "w:tblGrid" if in_tbl_grid && tbl_grid_change_depth == 0 => {
                        in_tbl_grid = false;
                        tbl_grid_span = Some(ByteSpan {
                            start: tbl_grid_start,
                            end: base + ev_end,
                        });
                    }
                    "w:trPrChange" if in_tr_pr => {
                        tr_pr_change_depth = tr_pr_change_depth.saturating_sub(1);
                    }
                    "w:trPr" if in_tr_pr && tr_pr_change_depth == 0 => {
                        in_tr_pr = false;
                        cur_tr_pr_span = Some(ByteSpan {
                            start: cur_tr_pr_start,
                            end: base + ev_end,
                        });
                    }
                    "w:tcBorders" if include_cells && in_tc_borders && tc_pr_change_depth == 0 => {
                        in_tc_borders = false;
                        if let Some(ref mut cell) = cur_cell
                            && let Some(ref mut pr) = cell.tc_pr
                        {
                            pr.existing_borders = Some(ByteSpan {
                                start: tc_borders_start,
                                end: base + ev_end,
                            });
                        }
                    }
                    "w:tcPrChange" if include_cells && in_tc_pr => {
                        tc_pr_change_depth = tc_pr_change_depth.saturating_sub(1);
                    }
                    "w:tcPr" if include_cells && in_tc_pr && tc_pr_change_depth == 0 => {
                        in_tc_pr = false;
                        if let Some(ref mut cell) = cur_cell
                            && let Some(ref mut pr) = cell.tc_pr
                        {
                            pr.close_start = Some(base + ev_start);
                            pr.full_span.end = base + ev_end;
                        }
                    }
                    "w:tc" if in_tc => {
                        in_tc = false;
                        in_tc_pr = false;
                        tc_pr_change_depth = 0;
                        in_tc_borders = false;
                        para_depth = 0;
                        if include_cells && let Some(cell) = cur_cell.take() {
                            cell_slots.push(cell);
                        }
                    }
                    "w:tr" => {
                        if let (Some(r_idx), Some(open_end)) =
                            (cur_row_idx.take(), cur_tr_open_end.take())
                        {
                            row_pr_slots.push((r_idx, open_end, cur_tr_pr_span.take()));
                        }
                        in_tr_pr = false;
                        tr_pr_change_depth = 0;
                        in_tc = false;
                        para_depth = 0;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(TablePrSlots {
        tbl_open_end,
        tbl_pr_span,
        tbl_grid_span,
        row_pr_slots,
        cell_slots,
    })
}

/// Appends parameterized table border preset patches for `table_idx` into `patches`
/// without reparsing `doc_xml`.
pub fn table_style_preset_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    preset: TablePreset,
    repeat_header: bool,
    cant_split: bool,
    patches: &mut PatchSet,
) -> Result<EditReport, ReviewError> {
    table_style_preset_into_patches_with_track(
        doc_xml,
        index,
        table_idx,
        preset,
        repeat_header,
        cant_split,
        patches,
        None,
    )
}

/// Appends parameterized table border preset patches for `table_idx` into `patches`,
/// emitting `<w:tblPrChange>`, `<w:trPrChange>`, and `<w:tcPrChange>` revisions when
/// `tracker` is `Some`.
#[allow(clippy::too_many_arguments)]
pub fn table_style_preset_into_patches_with_track(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    preset: TablePreset,
    repeat_header: bool,
    cant_split: bool,
    patches: &mut PatchSet,
    mut tracker: Option<&mut TrackChangeBuilder>,
) -> Result<EditReport, ReviewError> {
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    let total_rows = rows.len();

    let TablePrSlots {
        tbl_open_end,
        tbl_pr_span,
        row_pr_slots,
        cell_slots,
        ..
    } = scan_table_pr_slots(doc_xml, tbl.span, true)?;

    let tbl_insert_offset = tbl_open_end.ok_or_else(|| {
        ReviewError::Edit(format!(
            "failed to locate <w:tbl> opening tag for table {table_idx}"
        ))
    })?;

    let mut local_patches = PatchSet::new();
    let mut tracked_emitted = false;
    let mut updated_count = 0usize;

    let mut tbl_children = if let Some(sp) = tbl_pr_span {
        parse_raw_children(sp.slice(doc_xml))?.1
    } else {
        Vec::new()
    };
    let prior_tbl_children = tbl_children.clone();
    upsert_ranked_child(
        &mut tbl_children,
        "w:tblBorders",
        preset_tbl_borders(preset).to_string(),
        tbl_pr_child_rank,
    );
    if preset == TablePreset::ThreeLine || is_full_width_table(&tbl_children, doc_xml, tbl.span) {
        ensure_centered_if_unaligned(&mut tbl_children);
    }
    let tbl_changed = prop_children_changed(
        PropChangeKind::TblPr,
        prior_tbl_children
            .iter()
            .map(|(n, r)| (n.as_str(), r.as_str())),
        tbl_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
    );
    if tracker.is_none() || tbl_changed {
        if tbl_changed && let Some(tb) = tracker.as_deref_mut() {
            let change_xml =
                tb.build_prop_change_from_raw_children(PropChangeKind::TblPr, &prior_tbl_children);
            upsert_ranked_child(
                &mut tbl_children,
                "w:tblPrChange",
                change_xml,
                tbl_pr_child_rank,
            );
            tracked_emitted = true;
        }
        let tbl_pr_xml = render_pr_container("w:tblPr", &tbl_children);
        if let Some(sp) = tbl_pr_span {
            local_patches.replace(sp, tbl_pr_xml);
        } else {
            local_patches.insert_at(tbl_insert_offset, tbl_pr_xml);
        }
        updated_count += 1;
    }

    if repeat_header || cant_split {
        for (r_idx, tr_open_end, tr_pr_span) in row_pr_slots {
            let need_header = repeat_header && r_idx == 0;
            if !need_header && !cant_split {
                continue;
            }
            let mut tr_children = if let Some(sp) = tr_pr_span {
                parse_raw_children(sp.slice(doc_xml))?.1
            } else {
                Vec::new()
            };
            let prior_tr_children = tr_children.clone();
            if cant_split {
                upsert_ranked_child(
                    &mut tr_children,
                    "w:cantSplit",
                    "<w:cantSplit/>".to_string(),
                    tr_pr_child_rank,
                );
            }
            if need_header {
                upsert_ranked_child(
                    &mut tr_children,
                    "w:tblHeader",
                    "<w:tblHeader/>".to_string(),
                    tr_pr_child_rank,
                );
            }
            let tr_changed = prop_children_changed(
                PropChangeKind::TrPr,
                prior_tr_children
                    .iter()
                    .map(|(n, r)| (n.as_str(), r.as_str())),
                tr_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
            );
            if tracker.is_none() || tr_changed {
                if tr_changed && let Some(tb) = tracker.as_deref_mut() {
                    let change_xml = tb.build_prop_change_from_raw_children(
                        PropChangeKind::TrPr,
                        &prior_tr_children,
                    );
                    upsert_ranked_child(
                        &mut tr_children,
                        "w:trPrChange",
                        change_xml,
                        tr_pr_child_rank,
                    );
                    tracked_emitted = true;
                }
                let tr_pr_xml = render_pr_container("w:trPr", &tr_children);
                if let Some(sp) = tr_pr_span {
                    local_patches.replace(sp, tr_pr_xml);
                } else {
                    local_patches.insert_at(tr_open_end, tr_pr_xml);
                }
            }
        }
    }

    for slot in &cell_slots {
        let has_existing_borders = slot
            .tc_pr
            .as_ref()
            .and_then(|pr| pr.existing_borders)
            .is_some();
        let Some(borders_xml) =
            preset_cell_borders_xml(preset, slot.row_idx, total_rows, has_existing_borders)
        else {
            continue;
        };

        if let Some(tb) = tracker.as_deref_mut() {
            let mut tc_children = if let Some(ref pr) = slot.tc_pr {
                parse_raw_children(pr.full_span.slice(doc_xml))?.1
            } else {
                Vec::new()
            };
            let prior_tc_children = tc_children.clone();
            upsert_tc_pr_child(&mut tc_children, "w:tcBorders", borders_xml);
            let tc_changed = prop_children_changed(
                PropChangeKind::TcPr,
                prior_tc_children
                    .iter()
                    .map(|(n, r)| (n.as_str(), r.as_str())),
                tc_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
            );
            if tc_changed {
                let change_xml = tb
                    .build_prop_change_from_raw_children(PropChangeKind::TcPr, &prior_tc_children);
                upsert_tc_pr_child(&mut tc_children, "w:tcPrChange", change_xml);
                tracked_emitted = true;
                let rebuilt = render_tc_pr(&tc_children);
                if let Some(ref pr) = slot.tc_pr {
                    local_patches.replace(pr.full_span, rebuilt);
                } else {
                    local_patches.insert_at(slot.tc_open_end, rebuilt);
                }
                updated_count += 1;
            }
        } else {
            patch_borders_container(
                doc_xml,
                &mut local_patches,
                slot.tc_pr.as_ref(),
                slot.tc_open_end,
                "w:tcPr",
                &borders_xml,
            );
            updated_count += 1;
        }
    }

    let action_name = match preset {
        TablePreset::ThreeLine => "table_style_three_line".to_string(),
        other => format!("table_style_{}", other.as_str()),
    };
    patches.extend(local_patches);
    Ok(EditReport {
        action: action_name,
        para_idx: table_idx,
        replacements: updated_count,
        track_changes: tracked_emitted,
    })
}

/// Applies a parameterized table border preset (`three-line`, `apa`, `ieee`, or `grid`)
/// to `table_idx` with explicit control over repeating header row 0 (`w:tblHeader`) and
/// row-break protection (`w:cantSplit`). Preserves existing table/cell widths, spans, and
/// all cell contents via `PatchSet`.
pub fn table_style_preset(
    doc_xml: &str,
    table_idx: usize,
    preset: TablePreset,
    repeat_header: bool,
    cant_split: bool,
) -> Result<(String, EditReport), ReviewError> {
    table_style_preset_with_track(doc_xml, table_idx, preset, repeat_header, cant_split, None)
}

/// Applies a parameterized table border preset with optional Track Changes property-revision
/// emission (`<w:tblPrChange>`, `<w:trPrChange>`, `<w:tcPrChange>`) when `track` is `Some`.
pub fn table_style_preset_with_track(
    doc_xml: &str,
    table_idx: usize,
    preset: TablePreset,
    repeat_header: bool,
    cant_split: bool,
    track: Option<&FormatTrackOptions>,
) -> Result<(String, EditReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let mut tracker = track.map(|t| t.builder_for_doc(doc_xml));
    let mut patches = PatchSet::new();
    let rep = table_style_preset_into_patches_with_track(
        doc_xml,
        &index,
        table_idx,
        preset,
        repeat_header,
        cant_split,
        &mut patches,
        tracker.as_mut(),
    )?;
    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };
    Ok((updated, rep))
}

fn has_negative_tbl_ind(tbl_children: &[(String, String)]) -> bool {
    let Some((_, raw)) = tbl_children.iter().find(|(n, _)| n == "w:tblInd") else {
        return false;
    };
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event()
        && let Some(val) = wordx_span::attr_value_strict(e, "w:w")
    {
        return val.trim().parse::<i64>().is_ok_and(|w| w < 0);
    }
    false
}

fn current_tbl_jc_val(tbl_children: &[(String, String)]) -> Option<String> {
    let (_, raw) = tbl_children.iter().find(|(n, _)| n == "w:jc")?;
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event() {
        return wordx_span::attr_value_strict(e, "w:val").map(|v| v.trim().to_ascii_lowercase());
    }
    None
}

fn ensure_centered_if_unaligned(tbl_children: &mut Vec<(String, String)>) {
    let should_center = match current_tbl_jc_val(tbl_children).as_deref() {
        None => true,
        Some("left" | "start") => !has_negative_tbl_ind(tbl_children),
        Some(_) => false,
    };
    if should_center {
        upsert_ranked_child(
            tbl_children,
            "w:jc",
            r#"<w:jc w:val="center"/>"#.to_string(),
            tbl_pr_child_rank,
        );
    }
}

fn is_full_width_table(
    tbl_children: &[(String, String)],
    doc_xml: &str,
    tbl_span: ByteSpan,
) -> bool {
    let usable_w = section_usable_width_twips_at_offset(doc_xml, tbl_span.start);
    if let Some((_, raw)) = tbl_children.iter().find(|(n, _)| n == "w:tblW") {
        let mut reader = Reader::from_str(raw);
        if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event() {
            let w_type = wordx_span::attr_value_strict(e, "w:type")
                .unwrap_or_else(|| "dxa".to_string())
                .trim()
                .to_ascii_lowercase();
            let w_val =
                wordx_span::attr_value_strict(e, "w:w").and_then(|v| v.trim().parse::<u32>().ok());
            match (w_type.as_str(), w_val) {
                ("pct", Some(pct)) => return pct >= 5000,
                ("dxa" | "", Some(dxa)) => return dxa >= usable_w,
                _ => {}
            }
        }
    }
    let grid_sum: u32 = parse_tbl_grid_col_widths(doc_xml, tbl_span).iter().sum();
    grid_sum >= usable_w
}

fn tbl_pr_child_rank(name: &str) -> u8 {
    match name {
        "w:tblStyle" => 1,
        "w:tblpPr" => 2,
        "w:tblOverlap" => 3,
        "w:bidiVisual" => 4,
        "w:tblStyleRowBandSize" => 5,
        "w:tblStyleColBandSize" => 6,
        "w:tblW" => 7,
        "w:jc" => 8,
        "w:tblCellSpacing" => 9,
        "w:tblInd" => 10,
        "w:tblBorders" => 11,
        "w:shd" => 12,
        "w:tblLayout" => 13,
        "w:tblCellMar" => 14,
        "w:tblLook" => 15,
        "w:tblCaption" => 16,
        "w:tblDescription" => 17,
        "w:tblPrChange" => 25,
        _ => 20,
    }
}

fn tr_pr_child_rank(name: &str) -> u8 {
    match name {
        "w:cnfStyle" => 1,
        "w:divId" => 2,
        "w:gridBefore" => 3,
        "w:gridAfter" => 4,
        "w:wBefore" => 5,
        "w:wAfter" => 6,
        "w:cantSplit" => 7,
        "w:trHeight" => 8,
        "w:tblHeader" => 9,
        "w:tblCellSpacing" => 10,
        "w:jc" => 11,
        "w:hidden" => 12,
        "w:ins" => 13,
        "w:del" => 14,
        "w:trPrChange" => 20,
        _ => 16,
    }
}

fn tc_pr_child_rank(name: &str) -> u8 {
    match name {
        "w:cnfStyle" => 1,
        "w:tcW" => 2,
        "w:gridSpan" => 3,
        "w:hMerge" => 4,
        "w:vMerge" => 5,
        "w:tcBorders" => 6,
        "w:shd" => 7,
        "w:noWrap" => 8,
        "w:tcMar" => 9,
        "w:textDirection" => 10,
        "w:tcFitText" => 11,
        "w:vAlign" => 12,
        "w:hideMark" => 13,
        "w:headers" => 14,
        "w:cellIns" | "w:cellDel" | "w:cellMerge" => 15,
        "w:tcPrChange" => 20,
        _ => 18,
    }
}

fn render_pr_container(tag_name: &str, children: &[(String, String)]) -> String {
    if children.is_empty() {
        String::new()
    } else {
        let inner: String = children.iter().map(|(_, r)| r.as_str()).collect();
        format!("<{tag_name}>{inner}</{tag_name}>")
    }
}

fn extract_cell_tc_pr_children(
    doc_xml: &str,
    cell: &TableCellSpan,
) -> Result<(String, Option<ByteSpan>, Vec<(String, String)>), ReviewError> {
    let tc_xml = cell.span.slice(doc_xml);
    let open_end_rel = tc_xml.find('>').map(|i| i + 1).unwrap_or(tc_xml.len());
    let tc_open_tag = tc_xml[..open_end_rel].to_string();

    let mut reader = Reader::from_str(tc_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut tc_pr_start = 0usize;
    let mut tc_pr_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:tcPr" {
                    tc_pr_start = ev_start;
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:tcPr" {
                    tc_pr_span = Some(ByteSpan {
                        start: cell.span.start + ev_start,
                        end: cell.span.start + ev_end,
                    });
                    break;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 1 && e.name().as_ref() == "w:tcPr" {
                    tc_pr_span = Some(ByteSpan {
                        start: cell.span.start + tc_pr_start,
                        end: cell.span.start + ev_end,
                    });
                    break;
                }
            }
            _ => {}
        }
    }

    let children = if let Some(sp) = tc_pr_span {
        parse_raw_children(sp.slice(doc_xml))?.1
    } else {
        Vec::new()
    };

    Ok((tc_open_tag, tc_pr_span, children))
}

fn upsert_tc_pr_child(children: &mut Vec<(String, String)>, name: &str, raw_xml: String) {
    if let Some((_, existing)) = children.iter_mut().find(|(n, _)| n == name) {
        *existing = raw_xml;
    } else {
        let rank = tc_pr_child_rank(name);
        let pos = children
            .iter()
            .position(|(n, _)| tc_pr_child_rank(n) > rank)
            .unwrap_or(children.len());
        children.insert(pos, (name.to_string(), raw_xml));
    }
}

fn render_tc_pr(children: &[(String, String)]) -> String {
    if children.is_empty() {
        String::new()
    } else {
        let inner: String = children.iter().map(|(_, r)| r.as_str()).collect();
        format!("<w:tcPr>{inner}</w:tcPr>")
    }
}

fn parse_tc_w_dxa(children: &[(String, String)]) -> Option<u32> {
    let (_, raw) = children.iter().find(|(n, _)| n == "w:tcW")?;
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event() {
        let w_type =
            wordx_span::attr_value_strict(e, "w:type").unwrap_or_else(|| "dxa".to_string());
        if w_type == "dxa" || w_type.is_empty() {
            return wordx_span::attr_value_strict(e, "w:w")
                .and_then(|v| v.trim().parse::<u32>().ok());
        }
    }
    None
}

fn logical_cells_in_row(row: &TableRowSpan) -> Vec<(usize, usize, &TableCellSpan)> {
    let mut out = Vec::with_capacity(row.cells.len());
    let mut col = 0usize;
    for cell in &row.cells {
        let span = cell.grid_span.max(1);
        out.push((col, col + span, cell));
        col += span;
    }
    out
}

/// Cell vertical alignment values (`w:vAlign w:val="..."`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellVAlign {
    Top,
    Center,
    Bottom,
}

impl CellVAlign {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "top" => Ok(Self::Top),
            "center" | "middle" => Ok(Self::Center),
            "bottom" => Ok(Self::Bottom),
            other => Err(ReviewError::Edit(format!(
                "invalid cell vertical alignment '{other}' (expected top, center, or bottom)"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Center => "center",
            Self::Bottom => "bottom",
        }
    }
}

/// Table or cell horizontal alignment values (`w:jc w:val="..."`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableHAlign {
    Left,
    Center,
    Right,
}

impl TableHAlign {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" | "start" => Ok(Self::Left),
            "center" | "middle" => Ok(Self::Center),
            "right" | "end" => Ok(Self::Right),
            other => Err(ReviewError::Edit(format!(
                "invalid horizontal alignment '{other}' (expected left, center, or right)"
            ))),
        }
    }

    pub fn as_w_val(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

/// Table-level default cell padding (`<w:tblCellMar>`) in twips.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellMarginsSpec {
    pub top: Option<u32>,
    pub bottom: Option<u32>,
    pub left: Option<u32>,
    pub right: Option<u32>,
}

/// Specification for `table_set_props` covering row/cell/table properties.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePropsSpec {
    /// Target row indices (`None` defaults to `[0]` for `tbl_header: Some(true)` and all rows otherwise).
    pub rows: Option<Vec<usize>>,
    /// Target logical column indices (`None` targets all cells in the target rows).
    pub cols: Option<Vec<usize>>,
    /// Enable (`Some(true)`) or disable (`Some(false)`) `<w:tblHeader/>` (must remain contiguous `0..k`).
    pub tbl_header: Option<bool>,
    /// Enable (`Some(true)`) or disable (`Some(false)`) `<w:cantSplit/>` on target rows.
    pub cant_split: Option<bool>,
    /// Cell shading: `Some(Some(color))` sets `w:fill`, `Some(None)` removes `<w:shd>`.
    pub shading: Option<Option<String>>,
    /// Cell vertical alignment (`top` | `center` | `bottom`).
    pub v_align: Option<CellVAlign>,
    /// Horizontal alignment (`left` | `center` | `right`): sets `<w:tblPr><w:jc/>` when
    /// `rows`/`cols` are omitted, or cell paragraph `<w:pPr><w:jc/>` when `rows`/`cols` target cells.
    pub h_align: Option<TableHAlign>,
    /// Border preset (`three-line` | `apa` | `ieee` | `grid`) in strict `CT_TblPr`/`CT_TcPr` order.
    pub preset: Option<TablePreset>,
    /// Table-level `<w:tblCellMar>` cell padding in twips.
    pub cell_margins: Option<CellMarginsSpec>,
    /// Enable (`Some(true)`) or disable (`Some(false)`) `<w:tcFitText/>` on targeted cells.
    pub fit_text: Option<bool>,
}

fn patch_paragraph_h_align(
    doc_xml: &str,
    patches: &mut PatchSet,
    para_span: ByteSpan,
    jc_val: &str,
    tracker: Option<&mut TrackChangeBuilder>,
    tracked_emitted: &mut bool,
) -> Result<bool, ReviewError> {
    let para_xml = para_span.slice(doc_xml);
    if !para_xml.contains("</w:p>")
        && let Some(prefix) = para_xml.strip_suffix("/>")
    {
        let mut children = vec![("w:jc".to_string(), format!(r#"<w:jc w:val="{jc_val}"/>"#))];
        if let Some(tb) = tracker {
            let change_xml = tb.build_prop_change_from_raw_children(PropChangeKind::PPr, &[]);
            upsert_ranked_child(&mut children, "w:pPrChange", change_xml, ppr_rank);
            *tracked_emitted = true;
        }
        let ppr_xml = render_pr_container("w:pPr", &children);
        patches.replace(
            para_span,
            format!("{}>{}</w:p>", prefix.trim_end(), ppr_xml),
        );
        return Ok(true);
    }

    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut p_open_end: Option<usize> = None;
    let mut ppr_start = 0usize;
    let mut ppr_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.name().as_ref() == "w:p" {
                    p_open_end = Some(para_span.start + ev_end);
                } else if depth == 1 && e.name().as_ref() == "w:pPr" {
                    ppr_start = ev_start;
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:pPr" {
                    ppr_span = Some(ByteSpan {
                        start: para_span.start + ev_start,
                        end: para_span.start + ev_end,
                    });
                    break;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 1 && e.name().as_ref() == "w:pPr" {
                    ppr_span = Some(ByteSpan {
                        start: para_span.start + ppr_start,
                        end: para_span.start + ev_end,
                    });
                    break;
                }
            }
            _ => {}
        }
    }

    if let Some(sp) = ppr_span {
        let mut children = parse_raw_children(sp.slice(doc_xml))?.1;
        let prior_children = children.clone();
        upsert_ranked_child(
            &mut children,
            "w:jc",
            format!(r#"<w:jc w:val="{jc_val}"/>"#),
            ppr_rank,
        );
        let changed = prop_children_changed(
            PropChangeKind::PPr,
            prior_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
            children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
        );
        if tracker.is_none() || changed {
            if changed && let Some(tb) = tracker {
                let change_xml =
                    tb.build_prop_change_from_raw_children(PropChangeKind::PPr, &prior_children);
                upsert_ranked_child(&mut children, "w:pPrChange", change_xml, ppr_rank);
                *tracked_emitted = true;
            }
            patches.replace(sp, render_pr_container("w:pPr", &children));
            return Ok(true);
        }
        return Ok(false);
    } else if let Some(open_end) = p_open_end {
        let mut children = vec![("w:jc".to_string(), format!(r#"<w:jc w:val="{jc_val}"/>"#))];
        if let Some(tb) = tracker {
            let change_xml = tb.build_prop_change_from_raw_children(PropChangeKind::PPr, &[]);
            upsert_ranked_child(&mut children, "w:pPrChange", change_xml, ppr_rank);
            *tracked_emitted = true;
        }
        patches.insert_at(open_end, render_pr_container("w:pPr", &children));
        return Ok(true);
    }
    Ok(false)
}

fn cell_mar_rank(name: &str) -> u8 {
    match name {
        "w:top" => 1,
        "w:left" | "w:start" => 2,
        "w:bottom" => 3,
        "w:right" | "w:end" => 4,
        _ => 5,
    }
}

fn row_has_tbl_header(tr_children: &[(String, String)]) -> bool {
    let Some((_, raw)) = tr_children.iter().find(|(n, _)| n == "w:tblHeader") else {
        return false;
    };
    let mut reader = Reader::from_str(raw);
    if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event()
        && let Some(val) = wordx_span::attr_value_strict(e, "w:val")
    {
        return !matches!(val.trim(), "0" | "false" | "off");
    }
    true
}

fn extract_tbl_and_row_prs(
    doc_xml: &str,
    tbl_span: ByteSpan,
) -> Result<(usize, Option<ByteSpan>, Vec<(usize, Option<ByteSpan>)>), ReviewError> {
    let slots = scan_table_pr_slots(doc_xml, tbl_span, false)?;
    let open_end = slots
        .tbl_open_end
        .ok_or_else(|| ReviewError::Edit("failed to locate <w:tbl> opening tag".to_string()))?;
    let row_prs = slots
        .row_pr_slots
        .into_iter()
        .map(|(_, row_open_end, tr_pr_span)| (row_open_end, tr_pr_span))
        .collect();
    Ok((open_end, slots.tbl_pr_span, row_prs))
}

/// Appends row/cell/table property patches for `table_idx` into `patches` without
/// reparsing `doc_xml`.
pub fn table_set_props_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    spec: &TablePropsSpec,
    patches: &mut PatchSet,
) -> Result<EditReport, ReviewError> {
    table_set_props_into_patches_with_track(doc_xml, index, table_idx, spec, patches, None)
}

/// Appends row/cell/table property patches for `table_idx` into `patches`, emitting
/// `<w:tblPrChange>`, `<w:trPrChange>`, `<w:tcPrChange>`, and cell `<w:pPrChange>`
/// revisions when `tracker` is `Some`.
pub fn table_set_props_into_patches_with_track(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    spec: &TablePropsSpec,
    patches: &mut PatchSet,
    mut tracker: Option<&mut TrackChangeBuilder>,
) -> Result<EditReport, ReviewError> {
    if spec.tbl_header.is_none()
        && spec.cant_split.is_none()
        && spec.shading.is_none()
        && spec.v_align.is_none()
        && spec.h_align.is_none()
        && spec.preset.is_none()
        && spec.cell_margins.is_none()
        && spec.fit_text.is_none()
    {
        return Err(ReviewError::Edit(
            "specify at least one property to update (tbl_header, cant_split, shading, v_align, h_align, preset, cell_margins, or fit_text)".to_string(),
        ));
    }

    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    if rows.is_empty() {
        return Err(ReviewError::Edit(format!("table {table_idx} has 0 rows")));
    }

    if let Some(ref rs) = spec.rows {
        if rs.is_empty() {
            return Err(ReviewError::Edit("rows filter cannot be empty".to_string()));
        }
        for &r in rs {
            if r >= rows.len() {
                return Err(ReviewError::Edit(format!(
                    "row index {r} out of range (0..{}) in table {table_idx}",
                    rows.len()
                )));
            }
        }
    }

    let (tbl_open_end, tbl_pr_span, row_pr_slots) = extract_tbl_and_row_prs(doc_xml, tbl.span)?;
    if row_pr_slots.len() != rows.len() {
        return Err(ReviewError::Edit(format!(
            "internal row count mismatch in table {table_idx} ({} vs {})",
            row_pr_slots.len(),
            rows.len()
        )));
    }

    let mut row_tr_children: Vec<Vec<(String, String)>> = Vec::with_capacity(rows.len());
    for (_, tr_pr_sp) in &row_pr_slots {
        if let Some(sp) = tr_pr_sp {
            row_tr_children.push(parse_raw_children(sp.slice(doc_xml))?.1);
        } else {
            row_tr_children.push(Vec::new());
        }
    }

    // Validate tblHeader contiguity from row 0 BEFORE emitting patches.
    let mut header_target_set: Vec<bool> = vec![false; rows.len()];
    if let Some(enable_header) = spec.tbl_header {
        let current_headers: Vec<bool> = row_tr_children
            .iter()
            .map(|c| row_has_tbl_header(c))
            .collect();
        let mut next_headers = current_headers.clone();

        let target_rows: Vec<usize> = match &spec.rows {
            Some(rs) => rs.clone(),
            None => {
                if enable_header {
                    vec![0]
                } else {
                    (0..rows.len()).collect()
                }
            }
        };
        for &r in &target_rows {
            next_headers[r] = enable_header;
            header_target_set[r] = true;
        }

        for i in 1..next_headers.len() {
            if next_headers[i] && !next_headers[i - 1] {
                if !enable_header && header_target_set[0] && current_headers[i] {
                    return Err(ReviewError::Edit(format!(
                        "cannot disable w:tblHeader on row 0 while row {i} remains a header row (must remain contiguous starting from row 0)"
                    )));
                }
                return Err(ReviewError::Edit(format!(
                    "w:tblHeader must apply to a contiguous block starting from row 0 (cannot leave row {i} enabled without row {})",
                    i - 1
                )));
            }
        }
    }

    let normalized_shading: Option<Option<String>> = match &spec.shading {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("clear") {
                Some(None)
            } else {
                Some(Some(normalize_color(trimmed)?))
            }
        }
    };

    let mut local_patches = PatchSet::new();
    let patches_out = patches;
    let patches = &mut local_patches;
    let mut updates = 0usize;
    let mut tracked_emitted = false;

    let table_scoped_h_align = spec
        .h_align
        .filter(|_| spec.rows.is_none() && spec.cols.is_none());
    let cell_scoped_h_align = spec
        .h_align
        .filter(|_| spec.rows.is_some() || spec.cols.is_some());

    // 1. Table-level <w:jc/>, <w:tblBorders/> preset, and <w:tblCellMar> inside <w:tblPr>
    //    in strict ECMA-376 CT_TblPr child rank order.
    if spec.cell_margins.is_some() || spec.preset.is_some() || table_scoped_h_align.is_some() {
        let mut tbl_children = if let Some(sp) = tbl_pr_span {
            parse_raw_children(sp.slice(doc_xml))?.1
        } else {
            Vec::new()
        };
        let prior_tbl_children = tbl_children.clone();

        if let Some(ha) = table_scoped_h_align {
            upsert_ranked_child(
                &mut tbl_children,
                "w:jc",
                format!(r#"<w:jc w:val="{}"/>"#, ha.as_w_val()),
                tbl_pr_child_rank,
            );
        }

        if let Some(preset) = spec.preset {
            upsert_ranked_child(
                &mut tbl_children,
                "w:tblBorders",
                preset_tbl_borders(preset).to_string(),
                tbl_pr_child_rank,
            );
            if table_scoped_h_align.is_none()
                && (preset == TablePreset::ThreeLine
                    || is_full_width_table(&tbl_children, doc_xml, tbl.span))
            {
                ensure_centered_if_unaligned(&mut tbl_children);
            }
        }

        if let Some(ref mar) = spec.cell_margins {
            if mar.top.is_none()
                && mar.bottom.is_none()
                && mar.left.is_none()
                && mar.right.is_none()
            {
                return Err(ReviewError::Edit(
                    "cell_margins must specify at least one side (top, bottom, left, or right)"
                        .to_string(),
                ));
            }
            let mut mar_children = if let Some((_, existing_mar)) =
                tbl_children.iter().find(|(n, _)| n == "w:tblCellMar")
            {
                parse_raw_children(existing_mar)?.1
            } else {
                Vec::new()
            };
            if let Some(t) = mar.top {
                upsert_ranked_child(
                    &mut mar_children,
                    "w:top",
                    format!(r#"<w:top w:w="{t}" w:type="dxa"/>"#),
                    cell_mar_rank,
                );
            }
            if let Some(l) = mar.left {
                upsert_ranked_child(
                    &mut mar_children,
                    "w:left",
                    format!(r#"<w:left w:w="{l}" w:type="dxa"/>"#),
                    cell_mar_rank,
                );
            }
            if let Some(b) = mar.bottom {
                upsert_ranked_child(
                    &mut mar_children,
                    "w:bottom",
                    format!(r#"<w:bottom w:w="{b}" w:type="dxa"/>"#),
                    cell_mar_rank,
                );
            }
            if let Some(r) = mar.right {
                upsert_ranked_child(
                    &mut mar_children,
                    "w:right",
                    format!(r#"<w:right w:w="{r}" w:type="dxa"/>"#),
                    cell_mar_rank,
                );
            }
            let mar_xml = render_pr_container("w:tblCellMar", &mar_children);
            upsert_ranked_child(
                &mut tbl_children,
                "w:tblCellMar",
                mar_xml,
                tbl_pr_child_rank,
            );
        }

        let tbl_changed = prop_children_changed(
            PropChangeKind::TblPr,
            prior_tbl_children
                .iter()
                .map(|(n, r)| (n.as_str(), r.as_str())),
            tbl_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
        );
        if tracker.is_none() || tbl_changed {
            if tbl_changed && let Some(tb) = tracker.as_deref_mut() {
                let change_xml = tb.build_prop_change_from_raw_children(
                    PropChangeKind::TblPr,
                    &prior_tbl_children,
                );
                upsert_ranked_child(
                    &mut tbl_children,
                    "w:tblPrChange",
                    change_xml,
                    tbl_pr_child_rank,
                );
                tracked_emitted = true;
            }
            let tbl_pr_xml = render_pr_container("w:tblPr", &tbl_children);
            if let Some(sp) = tbl_pr_span {
                patches.replace(sp, tbl_pr_xml);
            } else {
                patches.insert_at(tbl_open_end, tbl_pr_xml);
            }
            updates += 1;
        }
    }

    // 2. Row-level <w:tblHeader/> and <w:cantSplit/> inside <w:trPr>.
    let cant_split_targets: Vec<bool> = if spec.cant_split.is_some() {
        let mut flags = vec![false; rows.len()];
        match &spec.rows {
            Some(rs) => {
                for &r in rs {
                    flags[r] = true;
                }
            }
            None => flags.fill(true),
        }
        flags
    } else {
        vec![false; rows.len()]
    };

    for r_idx in 0..rows.len() {
        let touch_header = header_target_set[r_idx];
        let touch_split = cant_split_targets[r_idx];
        if !touch_header && !touch_split {
            continue;
        }
        let mut tr_children = row_tr_children[r_idx].clone();
        let prior_tr_children = tr_children.clone();
        if touch_split {
            match spec.cant_split {
                Some(true) => upsert_ranked_child(
                    &mut tr_children,
                    "w:cantSplit",
                    "<w:cantSplit/>".to_string(),
                    tr_pr_child_rank,
                ),
                Some(false) => tr_children.retain(|(n, _)| n != "w:cantSplit"),
                None => {}
            }
        }
        if touch_header {
            match spec.tbl_header {
                Some(true) => upsert_ranked_child(
                    &mut tr_children,
                    "w:tblHeader",
                    "<w:tblHeader/>".to_string(),
                    tr_pr_child_rank,
                ),
                Some(false) => tr_children.retain(|(n, _)| n != "w:tblHeader"),
                None => {}
            }
        }

        let tr_changed = prop_children_changed(
            PropChangeKind::TrPr,
            prior_tr_children
                .iter()
                .map(|(n, r)| (n.as_str(), r.as_str())),
            tr_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
        );
        if tracker.is_some() && !tr_changed {
            continue;
        }
        if tr_changed && let Some(tb) = tracker.as_deref_mut() {
            let change_xml =
                tb.build_prop_change_from_raw_children(PropChangeKind::TrPr, &prior_tr_children);
            upsert_ranked_child(
                &mut tr_children,
                "w:trPrChange",
                change_xml,
                tr_pr_child_rank,
            );
            tracked_emitted = true;
        }

        let (tr_open_end, tr_pr_span) = row_pr_slots[r_idx];
        let rebuilt = render_pr_container("w:trPr", &tr_children);
        match (tr_pr_span, rebuilt.is_empty()) {
            (Some(sp), true) => patches.delete(sp),
            (Some(sp), false) => patches.replace(sp, rebuilt),
            (None, true) => continue,
            (None, false) => patches.insert_at(tr_open_end, rebuilt),
        }
        updates += 1;
    }

    // 3. Cell-level borders (from preset), <w:shd/>, <w:tcFitText/>, <w:vAlign/>, and cell <w:pPr><w:jc/>.
    let apply_cell_filter_props = normalized_shading.is_some()
        || spec.v_align.is_some()
        || cell_scoped_h_align.is_some()
        || spec.fit_text.is_some();
    if spec.preset.is_some() || apply_cell_filter_props {
        let mut target_row_flags = vec![false; rows.len()];
        match &spec.rows {
            Some(rs) => {
                for &r in rs {
                    target_row_flags[r] = true;
                }
            }
            None => target_row_flags.fill(true),
        }
        if let Some(ref cols) = spec.cols
            && cols.is_empty()
        {
            return Err(ReviewError::Edit("cols filter cannot be empty".to_string()));
        }

        for r_idx in 0..rows.len() {
            let row_targeted = target_row_flags[r_idx];
            if !row_targeted && spec.preset.is_none() {
                continue;
            }
            let mapped = logical_cells_in_row(&rows[r_idx]);
            let total_cols = mapped.last().map(|(_, e, _)| *e).unwrap_or(0);
            if row_targeted
                && apply_cell_filter_props
                && let Some(ref cols) = spec.cols
            {
                for &c in cols {
                    if c >= total_cols {
                        return Err(ReviewError::Edit(format!(
                            "logical col index {c} out of range (0..{total_cols}) in table {table_idx} row {r_idx}"
                        )));
                    }
                }
            }

            for (start_c, end_c, cell) in mapped {
                let in_cell_filter = row_targeted
                    && apply_cell_filter_props
                    && spec
                        .cols
                        .as_ref()
                        .is_none_or(|cols| cols.iter().any(|&c| c >= start_c && c < end_c));

                let (tc_open_tag, tc_pr_span, mut tc_pr_children) =
                    extract_cell_tc_pr_children(doc_xml, cell)?;
                let has_existing_borders = tc_pr_children.iter().any(|(n, _)| n == "w:tcBorders");
                let preset_borders = spec.preset.and_then(|p| {
                    preset_cell_borders_xml(p, r_idx, rows.len(), has_existing_borders)
                });
                let touch_tc_pr = preset_borders.is_some()
                    || (in_cell_filter
                        && (normalized_shading.is_some()
                            || spec.v_align.is_some()
                            || spec.fit_text.is_some()));

                if touch_tc_pr {
                    let prior_tc_children = tc_pr_children.clone();
                    let mut tc_pr_changed = false;
                    if let Some(borders_xml) = preset_borders {
                        upsert_ranked_child(
                            &mut tc_pr_children,
                            "w:tcBorders",
                            borders_xml,
                            tc_pr_child_rank,
                        );
                        tc_pr_changed = true;
                    }
                    if in_cell_filter {
                        if let Some(ref shd) = normalized_shading {
                            match shd {
                                Some(hex) => {
                                    upsert_ranked_child(
                                        &mut tc_pr_children,
                                        "w:shd",
                                        format!(
                                            r#"<w:shd w:val="clear" w:color="auto" w:fill="{}"/>"#,
                                            escape_xml_attr(hex)
                                        ),
                                        tc_pr_child_rank,
                                    );
                                    tc_pr_changed = true;
                                }
                                None => {
                                    let before = tc_pr_children.len();
                                    tc_pr_children.retain(|(n, _)| n != "w:shd");
                                    if tc_pr_children.len() != before {
                                        tc_pr_changed = true;
                                    }
                                }
                            }
                        }
                        if let Some(va) = spec.v_align {
                            upsert_ranked_child(
                                &mut tc_pr_children,
                                "w:vAlign",
                                format!(r#"<w:vAlign w:val="{}"/>"#, va.as_w_val()),
                                tc_pr_child_rank,
                            );
                            tc_pr_changed = true;
                        }
                        if let Some(fit) = spec.fit_text {
                            if fit {
                                let already_fit = tc_pr_children
                                    .iter()
                                    .any(|(n, raw)| n == "w:tcFitText" && raw == "<w:tcFitText/>");
                                if !already_fit {
                                    upsert_ranked_child(
                                        &mut tc_pr_children,
                                        "w:tcFitText",
                                        "<w:tcFitText/>".to_string(),
                                        tc_pr_child_rank,
                                    );
                                    tc_pr_changed = true;
                                }
                            } else {
                                let before = tc_pr_children.len();
                                tc_pr_children.retain(|(n, _)| n != "w:tcFitText");
                                if tc_pr_children.len() != before {
                                    tc_pr_changed = true;
                                }
                            }
                        }
                    }

                    if tc_pr_changed {
                        let effective_delta = prop_children_changed(
                            PropChangeKind::TcPr,
                            prior_tc_children
                                .iter()
                                .map(|(n, r)| (n.as_str(), r.as_str())),
                            tc_pr_children.iter().map(|(n, r)| (n.as_str(), r.as_str())),
                        );
                        if tracker.is_none() || effective_delta {
                            if effective_delta && let Some(tb) = tracker.as_deref_mut() {
                                let change_xml = tb.build_prop_change_from_raw_children(
                                    PropChangeKind::TcPr,
                                    &prior_tc_children,
                                );
                                upsert_tc_pr_child(&mut tc_pr_children, "w:tcPrChange", change_xml);
                                tracked_emitted = true;
                            }
                            let rebuilt = render_tc_pr(&tc_pr_children);
                            match (tc_pr_span, rebuilt.is_empty()) {
                                (Some(sp), true) => patches.delete(sp),
                                (Some(sp), false) => patches.replace(sp, rebuilt),
                                (None, true) => {}
                                (None, false) => {
                                    let tc_open_end = cell.span.start + tc_open_tag.len();
                                    patches.insert_at(tc_open_end, rebuilt);
                                }
                            }
                            updates += 1;
                        }
                    }
                }

                if in_cell_filter && let Some(ha) = cell_scoped_h_align {
                    for &p_span in &cell.paragraph_spans {
                        if patch_paragraph_h_align(
                            doc_xml,
                            patches,
                            p_span,
                            ha.as_w_val(),
                            tracker.as_deref_mut(),
                            &mut tracked_emitted,
                        )? {
                            updates += 1;
                        }
                    }
                }
            }
        }
    }

    patches_out.extend(local_patches);
    Ok(EditReport {
        action: "table_set_props".to_string(),
        para_idx: table_idx,
        replacements: updates,
        track_changes: tracked_emitted,
    })
}

/// Applies row properties (`<w:tblHeader/>`, `<w:cantSplit/>`), cell properties
/// (`<w:shd/>`, `<w:vAlign/>`, cell `<w:pPr><w:jc/>`), and/or table-level properties
/// (`<w:jc/>`, `<w:tblBorders/>` presets, `<w:tblCellMar>`) to `table_idx` in strict
/// ECMA-376 child element order via `PatchSet`.
/// Enforces the OOXML invariant that `<w:tblHeader/>` forms a contiguous block
/// starting from row 0 (`0..k`).
pub fn table_set_props(
    doc_xml: &str,
    table_idx: usize,
    spec: &TablePropsSpec,
) -> Result<(String, EditReport), ReviewError> {
    table_set_props_with_track(doc_xml, table_idx, spec, None)
}

/// Applies row/cell/table properties with optional Track Changes property-revision
/// emission (`<w:tblPrChange>`, `<w:trPrChange>`, `<w:tcPrChange>`, cell `<w:pPrChange>`)
/// when `track` is `Some`.
pub fn table_set_props_with_track(
    doc_xml: &str,
    table_idx: usize,
    spec: &TablePropsSpec,
    track: Option<&FormatTrackOptions>,
) -> Result<(String, EditReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let mut tracker = track.map(|t| t.builder_for_doc(doc_xml));
    let mut patches = PatchSet::new();
    let rep = table_set_props_into_patches_with_track(
        doc_xml,
        &index,
        table_idx,
        spec,
        &mut patches,
        tracker.as_mut(),
    )?;
    let updated = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };
    Ok((updated, rep))
}

/// Evaluation and insertion report returned by `table_set_formula`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableFormulaReport {
    pub action: String,
    pub table_idx: usize,
    pub row_idx: usize,
    pub col_idx: usize,
    pub expr: String,
    pub instruction: String,
    pub cached_value: String,
    pub numeric_value: f64,
    pub cells_evaluated: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormulaFunc {
    Sum,
    Average,
    Count,
    Min,
    Max,
}

impl FormulaFunc {
    fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "SUM" => Ok(Self::Sum),
            "AVERAGE" => Ok(Self::Average),
            "COUNT" => Ok(Self::Count),
            "MIN" => Ok(Self::Min),
            "MAX" => Ok(Self::Max),
            other => Err(ReviewError::Edit(format!(
                "unsupported table formula function '{other}' (expected SUM, AVERAGE, COUNT, MIN, or MAX)"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Sum => "SUM",
            Self::Average => "AVERAGE",
            Self::Count => "COUNT",
            Self::Min => "MIN",
            Self::Max => "MAX",
        }
    }
}

fn parse_cell_number(raw: &str) -> Option<f64> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(first) = s.chars().next()
        && matches!(first, '$' | '€' | '£' | '¥')
    {
        s = s[first.len_utf8()..].trim_start();
        if s.is_empty() {
            return None;
        }
    }
    if s.contains(',') {
        let stripped: String = s.chars().filter(|&c| c != ',').collect();
        let bytes = s.as_bytes();
        let valid_comma_shape = bytes
            .iter()
            .all(|&b| b.is_ascii_digit() || matches!(b, b',' | b'.' | b'+' | b'-'))
            && !s.starts_with(',')
            && !s.ends_with(',');
        if !valid_comma_shape {
            return None;
        }
        let v = stripped.parse::<f64>().ok()?;
        return v.is_finite().then_some(v);
    }
    let v = s.parse::<f64>().ok()?;
    v.is_finite().then_some(v)
}

fn parse_a1_ref(token: &str) -> Option<(usize, usize)> {
    let clean: String = token.trim().chars().filter(|&c| c != '$').collect();
    if clean.is_empty() {
        return None;
    }
    let split_idx = clean
        .char_indices()
        .find(|(_, c)| c.is_ascii_digit())
        .map(|(i, _)| i)?;
    if split_idx == 0 {
        return None;
    }
    let (col_str, row_str) = clean.split_at(split_idx);
    if !col_str.chars().all(|c| c.is_ascii_alphabetic())
        || !row_str.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mut col_1based = 0usize;
    for ch in col_str.bytes() {
        let val = usize::from(ch.to_ascii_uppercase() - b'A' + 1);
        col_1based = col_1based.checked_mul(26)?.checked_add(val)?;
    }
    let row_1based = row_str.parse::<usize>().ok()?;
    Some((row_1based.checked_sub(1)?, col_1based.checked_sub(1)?))
}

fn format_formula_number(val: f64) -> String {
    let clean = if val.abs() < 1e-12 { 0.0 } else { val };
    if (clean - clean.round()).abs() < 1e-9 && clean.abs() < 1e15 {
        format!("{:.0}", clean.round())
    } else {
        let s = format!("{clean:.9}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

fn collect_grid_cell<'a>(
    rows: &'a [TableRowSpan],
    r_idx: usize,
    logical_col: usize,
) -> Option<(usize, &'a TableCellSpan)> {
    let row = rows.get(r_idx)?;
    let mut cur = 0usize;
    for (phys_idx, cell) in row.cells.iter().enumerate() {
        let span = cell.grid_span.max(1);
        if logical_col >= cur && logical_col < cur + span {
            return Some((phys_idx, cell));
        }
        cur += span;
    }
    None
}

fn push_unique_numeric_cell(
    seen: &mut Vec<(usize, usize)>,
    values: &mut Vec<f64>,
    r_idx: usize,
    phys_idx: usize,
    cell: &TableCellSpan,
    skip_vmerge_continue: bool,
) {
    if skip_vmerge_continue && cell.v_merge.as_deref() == Some("continue") {
        return;
    }
    if seen.contains(&(r_idx, phys_idx)) {
        return;
    }
    seen.push((r_idx, phys_idx));
    if let Some(num) = parse_cell_number(&cell.text) {
        values.push(num);
    }
}

/// Evaluates `expr` (e.g. `SUM(ABOVE)`, `AVERAGE(LEFT)`, `COUNT(B2:B5)`, `MIN(RIGHT)`,
/// `MAX(BELOW)`) over numeric cells in `table_idx`, writes a valid Word formula field
/// (`<w:fldChar begin/>{ =EXPR }<w:fldChar separate/>cached_val<w:fldChar end/>`) into the
/// target logical cell `(row_idx, col_idx)` while preserving `<w:tcPr>`, `<w:pPr>`, `<w:rPr>`,
/// and any nested `<w:tbl>`, and returns the updated `word/document.xml` plus report.
pub fn table_set_formula(
    doc_xml: &str,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    expr: &str,
) -> Result<(String, TableFormulaReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    let target_row = rows.get(row_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "row index {row_idx} out of range (0..{}) in table {table_idx}",
            rows.len()
        ))
    })?;
    let target_cell = resolve_cell_by_logical_col(target_row, col_idx).map_err(|total_cols| {
        ReviewError::Edit(format!(
            "logical col index {col_idx} out of range (0..{total_cols}) in table {table_idx} row {row_idx}"
        ))
    })?;

    let stripped = expr.trim().strip_prefix('=').unwrap_or(expr.trim()).trim();
    let open_paren = stripped.find('(').ok_or_else(|| {
        ReviewError::Edit(format!(
            "invalid formula '{expr}': expected FUNC(ARGS), e.g. SUM(ABOVE)"
        ))
    })?;
    if !stripped.ends_with(')') {
        return Err(ReviewError::Edit(format!(
            "invalid formula '{expr}': missing closing ')'"
        )));
    }
    let func = FormulaFunc::parse(&stripped[..open_paren])?;
    let args_raw = stripped[open_paren + 1..stripped.len() - 1].trim();
    if args_raw.is_empty() {
        return Err(ReviewError::Edit(format!(
            "invalid formula '{expr}': empty argument list"
        )));
    }

    let mut seen_cells: Vec<(usize, usize)> = Vec::new();
    let mut values: Vec<f64> = Vec::new();
    let mut norm_args = Vec::new();

    for raw_tok in args_raw.split(',') {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            return Err(ReviewError::Edit(format!(
                "invalid formula '{expr}': empty argument around ','"
            )));
        }
        let upper = tok.to_ascii_uppercase();
        match upper.as_str() {
            "ABOVE" => {
                norm_args.push("ABOVE".to_string());
                for r in 0..row_idx {
                    if let Some((phys_idx, cell)) = collect_grid_cell(&rows, r, col_idx) {
                        push_unique_numeric_cell(
                            &mut seen_cells,
                            &mut values,
                            r,
                            phys_idx,
                            cell,
                            true,
                        );
                    }
                }
            }
            "BELOW" => {
                norm_args.push("BELOW".to_string());
                for r in (row_idx + 1)..rows.len() {
                    if let Some((phys_idx, cell)) = collect_grid_cell(&rows, r, col_idx) {
                        push_unique_numeric_cell(
                            &mut seen_cells,
                            &mut values,
                            r,
                            phys_idx,
                            cell,
                            true,
                        );
                    }
                }
            }
            "LEFT" => {
                norm_args.push("LEFT".to_string());
                for c in 0..col_idx {
                    if let Some((phys_idx, cell)) = collect_grid_cell(&rows, row_idx, c) {
                        push_unique_numeric_cell(
                            &mut seen_cells,
                            &mut values,
                            row_idx,
                            phys_idx,
                            cell,
                            false,
                        );
                    }
                }
            }
            "RIGHT" => {
                norm_args.push("RIGHT".to_string());
                let target_row_cols: usize =
                    target_row.cells.iter().map(|c| c.grid_span.max(1)).sum();
                for c in (col_idx + 1)..target_row_cols {
                    if let Some((phys_idx, cell)) = collect_grid_cell(&rows, row_idx, c) {
                        push_unique_numeric_cell(
                            &mut seen_cells,
                            &mut values,
                            row_idx,
                            phys_idx,
                            cell,
                            false,
                        );
                    }
                }
            }
            _ if tok.contains(':') => {
                let Some((a, b)) = tok.split_once(':') else {
                    unreachable!();
                };
                let (r1, c1) = parse_a1_ref(a).ok_or_else(|| {
                    ReviewError::Edit(format!("invalid cell reference '{a}' in formula '{expr}'"))
                })?;
                let (r2, c2) = parse_a1_ref(b).ok_or_else(|| {
                    ReviewError::Edit(format!("invalid cell reference '{b}' in formula '{expr}'"))
                })?;
                let (r_min, r_max) = (r1.min(r2), r1.max(r2));
                let (c_min, c_max) = (c1.min(c2), c1.max(c2));
                if r_max >= rows.len() {
                    return Err(ReviewError::Edit(format!(
                        "formula range '{tok}' row {} out of range (0..{})",
                        r_max + 1,
                        rows.len()
                    )));
                }
                norm_args.push(upper);
                for r in r_min..=r_max {
                    for c in c_min..=c_max {
                        if let Some((phys_idx, cell)) = collect_grid_cell(&rows, r, c) {
                            push_unique_numeric_cell(
                                &mut seen_cells,
                                &mut values,
                                r,
                                phys_idx,
                                cell,
                                true,
                            );
                        }
                    }
                }
            }
            _ => {
                if let Some((r, c)) = parse_a1_ref(tok) {
                    if r >= rows.len() {
                        return Err(ReviewError::Edit(format!(
                            "formula cell '{tok}' row {} out of range (0..{})",
                            r + 1,
                            rows.len()
                        )));
                    }
                    let (phys_idx, cell) = collect_grid_cell(&rows, r, c).ok_or_else(|| {
                        ReviewError::Edit(format!(
                            "formula cell '{tok}' column out of range in row {}",
                            r + 1
                        ))
                    })?;
                    norm_args.push(upper);
                    push_unique_numeric_cell(
                        &mut seen_cells,
                        &mut values,
                        r,
                        phys_idx,
                        cell,
                        false,
                    );
                } else if let Some(lit) = parse_cell_number(tok) {
                    norm_args.push(tok.to_string());
                    values.push(lit);
                } else {
                    return Err(ReviewError::Edit(format!(
                        "unsupported formula argument '{tok}' in '{expr}' (expected ABOVE, BELOW, LEFT, RIGHT, A1:B2, A1, or number)"
                    )));
                }
            }
        }
    }

    let numeric_value = match func {
        FormulaFunc::Sum => values.iter().sum::<f64>(),
        FormulaFunc::Count => values.len() as f64,
        FormulaFunc::Average => {
            if values.is_empty() {
                return Err(ReviewError::Edit(format!(
                    "formula '{expr}' found no numeric cells to average"
                )));
            }
            values.iter().sum::<f64>() / (values.len() as f64)
        }
        FormulaFunc::Min => values.iter().copied().reduce(f64::min).ok_or_else(|| {
            ReviewError::Edit(format!("formula '{expr}' found no numeric cells for MIN"))
        })?,
        FormulaFunc::Max => values.iter().copied().reduce(f64::max).ok_or_else(|| {
            ReviewError::Edit(format!("formula '{expr}' found no numeric cells for MAX"))
        })?,
    };

    let norm_expr = format!("={}({})", func.as_str(), norm_args.join(","));
    let instruction = format!(" {norm_expr} ");
    let cached_value = format_formula_number(numeric_value);

    let tpl = if let Some(first_p) = target_cell.paragraph_spans.first() {
        extract_para_style_template(first_p.slice(doc_xml))
    } else {
        Default::default()
    };
    let rpr = RunBuilder::from_style("", &tpl.run_style).build_rpr_xml();
    let instr_escaped = escape_xml_text(&instruction);
    let cached_escaped = escape_xml_text(&cached_value);
    let rebuilt_para = format!(
        r#"<w:p>{p_pr}<w:r>{rpr}<w:fldChar w:fldCharType="begin"/></w:r><w:r>{rpr}<w:instrText xml:space="preserve">{instr_escaped}</w:instrText></w:r><w:r>{rpr}<w:fldChar w:fldCharType="separate"/></w:r><w:r>{rpr}<w:t>{cached_escaped}</w:t></w:r><w:r>{rpr}<w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        p_pr = tpl.p_pr_xml,
    );

    let mut patches = PatchSet::new();
    patch_cell_paragraphs_preserving_nested_tables(
        &mut patches,
        doc_xml,
        target_cell,
        0,
        rebuilt_para,
        false,
    );
    let updated = patches.apply(doc_xml)?;

    Ok((
        updated,
        TableFormulaReport {
            action: "table_set_formula".to_string(),
            table_idx,
            row_idx,
            col_idx,
            expr: norm_expr,
            instruction,
            cached_value,
            numeric_value,
            cells_evaluated: values.len(),
        },
    ))
}

/// Supported formats for `table_export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TableExportFormat {
    Csv,
    Tsv,
    Md,
    Json,
}

impl TableExportFormat {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "csv" => Ok(Self::Csv),
            "tsv" => Ok(Self::Tsv),
            "md" | "markdown" => Ok(Self::Md),
            "json" => Ok(Self::Json),
            other => Err(ReviewError::Edit(format!(
                "unsupported table export format '{other}' (expected csv, tsv, md, or json)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Md => "md",
            Self::Json => "json",
        }
    }
}

/// Export payload returned by `table_export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableExportReport {
    pub table_idx: usize,
    pub format: TableExportFormat,
    pub rows: usize,
    pub cols: usize,
    pub has_nested_tables: bool,
    pub content: String,
    pub matrix: Vec<Vec<String>>,
}

/// Options for creating and inserting a styled `<w:tbl>` from delimited CSV/TSV data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableFromCsvOptions {
    pub after: Option<String>,
    pub preset: Option<TablePreset>,
    pub has_header: bool,
    pub delimiter: char,
}

impl Default for TableFromCsvOptions {
    fn default() -> Self {
        Self {
            after: None,
            preset: None,
            has_header: false,
            delimiter: ',',
        }
    }
}

/// Outcome returned by `table_from_csv`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableFromCsvReport {
    pub action: String,
    pub table_idx: usize,
    pub rows: usize,
    pub cols: usize,
    pub has_header: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<TablePreset>,
}

fn escape_rfc4180_field(field: &str, delimiter: char) -> String {
    let needs_quote = field.contains(delimiter)
        || field.contains('"')
        || field.contains('\n')
        || field.contains('\r');
    if !needs_quote {
        return field.to_string();
    }
    let mut out = String::with_capacity(field.len() + 4);
    out.push('"');
    for ch in field.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn extract_normalized_table_matrix(rows: &[TableRowSpan]) -> (Vec<Vec<String>>, usize, bool) {
    let num_cols = rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.grid_span.max(1)).sum::<usize>())
        .max()
        .unwrap_or(0);
    let mut has_nested = false;
    let mut matrix = Vec::with_capacity(rows.len());

    for row in rows {
        let mut out_row = vec![String::new(); num_cols];
        let mut logical_col = 0usize;
        for cell in &row.cells {
            if cell.has_nested_table {
                has_nested = true;
            }
            let span = cell.grid_span.max(1);
            if logical_col < num_cols && cell.v_merge.as_deref() != Some("continue") {
                out_row[logical_col] = cell.text.clone();
            }
            logical_col += span;
        }
        matrix.push(out_row);
    }

    (matrix, num_cols, has_nested)
}

/// Exports `table_idx` from `word/document.xml` into RFC-4180 `csv`, `tsv`, `md`, or `json`,
/// normalizing `<w:gridSpan>` and `<w:vMerge>` into a rectangular matrix and excluding
/// nested `<w:tbl>` body content from outer cell values.
pub fn table_export(
    doc_xml: &str,
    table_idx: usize,
    format: TableExportFormat,
) -> Result<TableExportReport, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let parsed_rows = parse_table_structure(doc_xml, tbl.span)?;
    let (matrix, cols, has_nested_tables) = extract_normalized_table_matrix(&parsed_rows);

    let content = match format {
        TableExportFormat::Csv | TableExportFormat::Tsv => {
            let delim = if format == TableExportFormat::Csv {
                ','
            } else {
                '\t'
            };
            let sep = if format == TableExportFormat::Csv {
                ","
            } else {
                "\t"
            };
            matrix
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|cell| escape_rfc4180_field(cell, delim))
                        .collect::<Vec<_>>()
                        .join(sep)
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        TableExportFormat::Md => {
            if matrix.is_empty() || cols == 0 {
                String::new()
            } else {
                let fmt_md_row = |row: &[String]| -> String {
                    let cells: Vec<String> = row
                        .iter()
                        .map(|c| {
                            c.replace('\r', "")
                                .replace('\n', "<br>")
                                .replace('|', "\\|")
                        })
                        .collect();
                    format!("| {} |", cells.join(" | "))
                };
                let mut lines = Vec::with_capacity(matrix.len() + 1);
                lines.push(fmt_md_row(&matrix[0]));
                let sep_cells = vec!["---"; cols].join(" | ");
                lines.push(format!("| {sep_cells} |"));
                for r in matrix.iter().skip(1) {
                    lines.push(fmt_md_row(r));
                }
                lines.join("\n")
            }
        }
        TableExportFormat::Json => format_matrix_json(&matrix),
    };

    Ok(TableExportReport {
        table_idx,
        format,
        rows: matrix.len(),
        cols,
        has_nested_tables,
        content,
        matrix,
    })
}

fn push_escaped_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            '\x08' => out.push_str(r#"\b"#),
            '\x0c' => out.push_str(r#"\f"#),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!(r#"\u{:04x}"#, c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_matrix_json(matrix: &[Vec<String>]) -> String {
    if matrix.is_empty() {
        return "[]".to_string();
    }
    let mut out = String::from("[\n");
    for (r_idx, row) in matrix.iter().enumerate() {
        out.push_str("  [");
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push_str(", ");
            }
            push_escaped_json_str(&mut out, cell);
        }
        out.push(']');
        if r_idx + 1 < matrix.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push(']');
    out
}

/// Parses RFC-4180 delimited text (`csv` or `tsv`) into normalized rectangular rows.
pub fn parse_delimited_csv(input: &str, delimiter: char) -> Result<Vec<Vec<String>>, ReviewError> {
    let trimmed_bom = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_field = String::new();
    let mut in_quotes = false;
    let mut field_started = false;

    let mut chars = trimmed_bom.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                cur_field.push('\n');
            } else {
                cur_field.push(ch);
            }
            continue;
        }

        if ch == '"' && !field_started {
            in_quotes = true;
            field_started = true;
        } else if ch == delimiter {
            cur_row.push(std::mem::take(&mut cur_field));
            field_started = false;
        } else if ch == '\r' || ch == '\n' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            cur_row.push(std::mem::take(&mut cur_field));
            rows.push(std::mem::take(&mut cur_row));
            field_started = false;
        } else {
            cur_field.push(ch);
            field_started = true;
        }
    }

    if in_quotes {
        return Err(ReviewError::Edit("unclosed quote in CSV input".to_string()));
    }

    if field_started || !cur_row.is_empty() {
        cur_row.push(cur_field);
        rows.push(cur_row);
    }

    if rows.is_empty() || rows.iter().all(|r| r.iter().all(|c| c.is_empty())) {
        return Err(ReviewError::Edit("CSV input contains no rows".to_string()));
    }

    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    for r in &mut rows {
        if r.len() < max_cols {
            r.resize(max_cols, String::new());
        }
    }
    Ok(rows)
}

fn parse_flexible_selector(raw: &str) -> Result<ParaSelector, ReviewError> {
    let t = raw.trim();
    let is_para = t.starts_with("id:")
        || t.starts_with("bm:")
        || (t.starts_with('p') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()))
        || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()));
    if is_para {
        ParaSelector::from_args(Some(t), None)
    } else {
        ParaSelector::from_args(None, Some(t))
    }
}

/// Parses RFC-4180 CSV/TSV data, builds an ECMA-376-compliant `<w:tbl>` (with optional
/// `TablePreset` border styling and header row), and inserts it into `word/document.xml`
/// after `opts.after` (or before trailing `<w:sectPr>` / `</w:body>`) via `PatchSet`.
pub fn table_from_csv(
    doc_xml: &str,
    csv_text: &str,
    opts: &TableFromCsvOptions,
) -> Result<(String, TableFromCsvReport), ReviewError> {
    let rows = parse_delimited_csv(csv_text, opts.delimiter)?;
    let num_rows = rows.len();
    let num_cols = rows[0].len().max(1);

    let index = DocumentIndex::parse(doc_xml)?;
    let mut after_para_in_table: Option<wordx_span::ParagraphSpan> = None;
    let (insert_offset, base_run_style) = if let Some(ref sel_raw) = opts.after {
        let sel = parse_flexible_selector(sel_raw)?;
        let p = resolve_paragraph(&index, &sel)?;
        if p.in_textbox {
            return Err(ReviewError::Edit(format!(
                "cannot insert table after textbox paragraph p{}",
                p.index
            )));
        }
        if p.in_table {
            after_para_in_table = Some(p.clone());
        }
        let tpl = extract_para_style_template(p.span.slice(doc_xml));
        (p.span.end, tpl.run_style)
    } else {
        let slots = find_body_section_slots(doc_xml)?;
        let pos = if let Some(trailing) = slots.last().filter(|s| s.is_body_trailing) {
            trailing.span.start
        } else {
            doc_xml.rfind("</w:body>").ok_or_else(|| {
                ReviewError::Xml("missing </w:body> in word/document.xml".to_string())
            })?
        };
        let tpl = index
            .paragraphs
            .last()
            .map(|p| extract_para_style_template(p.span.slice(doc_xml)))
            .unwrap_or_default();
        (pos, tpl.run_style)
    };

    let effective_preset = opts.preset.unwrap_or(TablePreset::Grid);
    let usable_w = section_usable_width_twips_at_offset(doc_xml, insert_offset).max(1200) as usize;
    let base_col_w = (usable_w / num_cols).max(1);
    let rem = usable_w.saturating_sub(base_col_w * num_cols);
    let col_widths: Vec<usize> = (0..num_cols)
        .map(|c| base_col_w + usize::from(c < rem))
        .collect();
    let total_w: usize = col_widths.iter().sum();
    let tbl_borders = preset_tbl_borders(effective_preset);
    let grid_cols: String = col_widths
        .iter()
        .map(|w| format!(r#"<w:gridCol w:w="{w}"/>"#))
        .collect();

    let mut rows_xml = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        let tr_pr = if opts.has_header && r_idx == 0 {
            "<w:trPr><w:cantSplit/><w:tblHeader/></w:trPr>"
        } else {
            "<w:trPr><w:cantSplit/></w:trPr>"
        };
        let tc_borders =
            preset_cell_borders_xml(effective_preset, r_idx, num_rows, false).unwrap_or_default();
        let is_header_row = opts.has_header && r_idx == 0;

        let mut cells_xml = String::new();
        for (c_idx, cell_val) in row.iter().enumerate() {
            let col_w = col_widths[c_idx];
            let mut paras_xml = String::new();
            for raw_line in cell_val.split('\n') {
                let line = raw_line.trim_end_matches('\r');
                if line.is_empty() {
                    paras_xml.push_str("<w:p/>");
                } else {
                    let run_xml = RunBuilder::from_style(line, &base_run_style)
                        .bold(is_header_row)
                        .build_xml();
                    paras_xml.push_str(&format!("<w:p>{run_xml}</w:p>"));
                }
            }
            cells_xml.push_str(&format!(
                r#"<w:tc><w:tcPr><w:tcW w:w="{col_w}" w:type="dxa"/>{tc_borders}</w:tcPr>{paras_xml}</w:tc>"#
            ));
        }
        rows_xml.push_str(&format!("<w:tr>{tr_pr}{cells_xml}</w:tr>"));
    }

    let mut tbl_xml = format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="{total_w}" w:type="dxa"/><w:jc w:val="center"/>{tbl_borders}<w:tblLook w:val="04A0"/></w:tblPr><w:tblGrid>{grid_cols}</w:tblGrid>{rows_xml}</w:tbl>"#
    );
    if let Some(ref p) = after_para_in_table
        && tc_needs_trailing_para_for_para(doc_xml, &index, p)
    {
        tbl_xml.push_str("<w:p/>");
    }

    let mut patches = PatchSet::new();
    patches.insert_at(insert_offset, tbl_xml);
    let updated = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated)?;

    let new_idx = DocumentIndex::parse(&updated)?;
    let table_idx = new_idx
        .tables
        .iter()
        .position(|t| t.span.start >= insert_offset)
        .unwrap_or_else(|| new_idx.tables.len().saturating_sub(1));

    Ok((
        updated,
        TableFromCsvReport {
            action: "table_from_csv".to_string(),
            table_idx,
            rows: num_rows,
            cols: num_cols,
            has_header: opts.has_header,
            preset: opts.preset,
        },
    ))
}

fn is_nontext_ooxml_tag(qname: &str) -> bool {
    matches!(
        qname,
        "m:oMath"
            | "m:oMathPara"
            | "w:drawing"
            | "w:pict"
            | "w:object"
            | "w:fldChar"
            | "w:fldSimple"
            | "w:instrText"
            | "w:sdt"
            | "w:ruby"
            | "w:hyperlink"
            | "w:footnoteReference"
            | "w:endnoteReference"
            | "w:ins"
            | "w:del"
            | "w:commentRangeStart"
            | "w:commentRangeEnd"
            | "w:commentReference"
            | "mc:AlternateContent"
    )
}

fn cell_outer_paras_have_nontext_ooxml(
    doc_xml: &str,
    cell: &TableCellSpan,
) -> Result<bool, ReviewError> {
    for p_span in &cell.paragraph_spans {
        let mut reader = Reader::from_str(p_span.slice(doc_xml));
        reader.config_mut().trim_text(false);
        let mut ppr_depth = 0usize;
        let mut rpr_depth = 0usize;
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) => {
                    let qn = e.name();
                    let name = qn.as_ref();
                    if name == "w:pPr" {
                        ppr_depth += 1;
                    } else if name == "w:rPr" {
                        rpr_depth += 1;
                    } else if ppr_depth == 0 && rpr_depth == 0 && is_nontext_ooxml_tag(name) {
                        return Ok(true);
                    }
                }
                Event::Empty(ref e) => {
                    let qn = e.name();
                    if ppr_depth == 0 && rpr_depth == 0 && is_nontext_ooxml_tag(qn.as_ref()) {
                        return Ok(true);
                    }
                }
                Event::End(ref e) => match e.name().as_ref() {
                    "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                    "w:rPr" => rpr_depth = rpr_depth.saturating_sub(1),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    Ok(false)
}

fn build_absorbed_cells_xml(
    doc_xml: &str,
    lead: &TableCellSpan,
    absorbed_cells: &[(&TableCellSpan, bool)],
    plain_opts: &EditOptions,
) -> Result<String, ReviewError> {
    let mut out = String::new();
    for &(c, has_nontext) in absorbed_cells {
        if has_nontext {
            if let (Some(fp), Some(lp)) = (c.paragraph_spans.first(), c.paragraph_spans.last()) {
                out.push_str(&doc_xml[fp.start..lp.end]);
            }
        } else if !c.text.trim().is_empty() {
            out.push_str(&build_cell_paragraphs_xml(
                doc_xml, lead, &c.text, plain_opts, "", None,
            )?);
        }
    }
    Ok(out)
}

/// Merges the rectangular logical cell region `[r1..=r2] x [c1..=c2]` in `table_idx`,
/// combining non-empty cell text cleanly into the top-left cell and updating
/// `<w:gridSpan>` and `<w:vMerge>` via `PatchSet`.
pub fn table_merge_cells(
    doc_xml: &str,
    table_idx: usize,
    r1: usize,
    c1: usize,
    r2: usize,
    c2: usize,
) -> Result<String, ReviewError> {
    let (r_min, r_max) = (r1.min(r2), r1.max(r2));
    let (c_min, c_max) = (c1.min(c2), c1.max(c2));

    let index = DocumentIndex::parse(doc_xml)?;
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    if r_max >= rows.len() {
        return Err(ReviewError::Edit(format!(
            "row range {r_min}..={r_max} out of range (0..{}) in table {table_idx}",
            rows.len()
        )));
    }
    if r_min == r_max && c_min == c_max {
        return Ok(doc_xml.to_string());
    }

    let mut per_row_cells: Vec<Vec<&TableCellSpan>> = Vec::with_capacity(r_max - r_min + 1);
    let mut combined_texts: Vec<String> = Vec::new();

    for r in r_min..=r_max {
        let mapped = logical_cells_in_row(&rows[r]);
        let total_cols = mapped.last().map(|(_, e, _)| *e).unwrap_or(0);
        if c_max >= total_cols {
            return Err(ReviewError::Edit(format!(
                "col range {c_min}..={c_max} out of range (0..{total_cols}) in table {table_idx} row {r}"
            )));
        }

        let mut intersecting = Vec::new();
        for (start_c, end_c, cell) in mapped {
            if end_c <= c_min || start_c > c_max {
                continue;
            }
            if start_c < c_min || end_c > c_max + 1 {
                return Err(ReviewError::Edit(format!(
                    "cannot merge row {r} across partial existing gridSpan [{start_c}..{end_c}) vs target [{c_min}..={c_max}]"
                )));
            }
            if !cell.text.trim().is_empty() {
                combined_texts.push(cell.text.clone());
            }
            intersecting.push(cell);
        }
        if intersecting.is_empty() {
            return Err(ReviewError::Edit(format!(
                "no cells found in table {table_idx} row {r} for columns {c_min}..={c_max}"
            )));
        }
        per_row_cells.push(intersecting);
    }

    let merged_grid_span = c_max - c_min + 1;
    let is_multi_row = r_max > r_min;
    let plain_opts = EditOptions {
        track_changes: false,
        author: "wordx".to_string(),
        date_iso: None,
        mode: crate::rich::RichMode::Plain,
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };

    for (offset_r, intersecting) in per_row_cells.iter().enumerate() {
        for (idx_c, cell) in intersecting.iter().enumerate() {
            let is_top_left = offset_r == 0 && idx_c == 0;
            if !is_top_left && cell.has_nested_table {
                return Err(ReviewError::Edit(format!(
                    "cannot merge cell ({}, {}) in table {table_idx}: absorbed cell contains a nested <w:tbl>",
                    cell.row_idx, cell.col_idx
                )));
            }
        }
    }

    if let Some(first_row_cells) = per_row_cells.first()
        && let Some(cont_cell) = first_row_cells
            .iter()
            .find(|c| c.v_merge.as_deref() == Some("continue"))
    {
        return Err(ReviewError::Edit(format!(
            "cannot merge across <w:vMerge> top boundary at row {} col {} in table {table_idx} (cell continues a vertical merge from an earlier row)",
            cont_cell.row_idx, cont_cell.col_idx
        )));
    }
    if r_max + 1 < rows.len()
        && let Some(last_row_cells) = per_row_cells.last()
        && last_row_cells.iter().any(|c| c.v_merge.is_some())
    {
        for (next_start, next_end, next_cell) in logical_cells_in_row(&rows[r_max + 1]) {
            if next_end > c_min
                && next_start <= c_max
                && next_cell.v_merge.as_deref() == Some("continue")
            {
                return Err(ReviewError::Edit(format!(
                    "cannot merge across <w:vMerge> bottom boundary at row {} col {} in table {table_idx} (vertical merge continues into row {})",
                    r_max,
                    next_cell.col_idx,
                    r_max + 1
                )));
            }
        }
    }

    let mut patches = PatchSet::new();
    for (offset_r, intersecting) in per_row_cells.iter().enumerate() {
        let lead = intersecting[0];
        let (tc_open_tag, tc_pr_span, mut tc_pr_children) =
            extract_cell_tc_pr_children(doc_xml, lead)?;

        // Sum dxa widths across horizontally merged cells if present.
        let mut width_sum = 0u32;
        let mut all_have_dxa = true;
        for c in intersecting {
            let (_, _, children) = extract_cell_tc_pr_children(doc_xml, c)?;
            if let Some(w) = parse_tc_w_dxa(&children) {
                width_sum += w;
            } else {
                all_have_dxa = false;
            }
        }
        if all_have_dxa && width_sum > 0 {
            upsert_tc_pr_child(
                &mut tc_pr_children,
                "w:tcW",
                format!(r#"<w:tcW w:w="{width_sum}" w:type="dxa"/>"#),
            );
        }

        if merged_grid_span > 1 {
            upsert_tc_pr_child(
                &mut tc_pr_children,
                "w:gridSpan",
                format!(r#"<w:gridSpan w:val="{merged_grid_span}"/>"#),
            );
        } else {
            tc_pr_children.retain(|(n, _)| n != "w:gridSpan");
        }

        if is_multi_row {
            if offset_r == 0 {
                upsert_tc_pr_child(
                    &mut tc_pr_children,
                    "w:vMerge",
                    r#"<w:vMerge w:val="restart"/>"#.to_string(),
                );
            } else {
                upsert_tc_pr_child(&mut tc_pr_children, "w:vMerge", "<w:vMerge/>".to_string());
            }
        } else {
            tc_pr_children.retain(|(n, _)| n != "w:vMerge");
        }

        let paras_xml = if offset_r == 0 {
            let lead_has_nontext = cell_outer_paras_have_nontext_ooxml(doc_xml, lead)?;
            let mut absorbed_cells: Vec<(&TableCellSpan, bool)> = Vec::new();
            let mut any_absorbed_nontext = false;
            let mut has_absorbed_content = false;
            for &c in per_row_cells.iter().flatten().skip(1) {
                let c_nontext = cell_outer_paras_have_nontext_ooxml(doc_xml, c)?;
                any_absorbed_nontext |= c_nontext;
                if c_nontext || !c.text.trim().is_empty() {
                    has_absorbed_content = true;
                }
                absorbed_cells.push((c, c_nontext));
            }

            if lead.has_nested_table {
                let body_start = tc_pr_span
                    .map(|s| s.end)
                    .unwrap_or(lead.span.start + tc_open_tag.len());
                let body_end = lead.span.end.saturating_sub("</w:tc>".len());
                let raw_body =
                    if lead.span.slice(doc_xml).ends_with("</w:tc>") && body_start <= body_end {
                        Some(&doc_xml[body_start..body_end])
                    } else {
                        None
                    };
                if !has_absorbed_content {
                    raw_body.unwrap_or("<w:p/>").to_string()
                } else if lead_has_nontext {
                    let absorbed_xml =
                        build_absorbed_cells_xml(doc_xml, lead, &absorbed_cells, &plain_opts)?;
                    let mut preserved = raw_body.unwrap_or("").to_string();
                    preserved.push_str(&absorbed_xml);
                    if preserved.is_empty() {
                        "<w:p/>".to_string()
                    } else {
                        preserved
                    }
                } else {
                    let rebuilt_outer = if any_absorbed_nontext {
                        let mut xml = String::new();
                        if !lead.text.trim().is_empty() {
                            for p in &lead.paragraph_spans {
                                xml.push_str(p.slice(doc_xml));
                            }
                        }
                        xml.push_str(&build_absorbed_cells_xml(
                            doc_xml,
                            lead,
                            &absorbed_cells,
                            &plain_opts,
                        )?);
                        xml
                    } else {
                        let joined = combined_texts.join("\n");
                        build_cell_paragraphs_xml(doc_xml, lead, &joined, &plain_opts, "", None)?
                    };
                    if let Some(body) = raw_body {
                        let mut body_patches = PatchSet::new();
                        patch_cell_paragraphs_preserving_nested_tables(
                            &mut body_patches,
                            doc_xml,
                            lead,
                            body_start,
                            rebuilt_outer,
                            true,
                        );
                        body_patches.apply(body)?
                    } else {
                        rebuilt_outer
                    }
                }
            } else if lead_has_nontext || any_absorbed_nontext {
                let mut combined_xml = String::new();
                if (lead_has_nontext || !lead.text.trim().is_empty())
                    && let (Some(fp), Some(lp)) =
                        (lead.paragraph_spans.first(), lead.paragraph_spans.last())
                {
                    combined_xml.push_str(&doc_xml[fp.start..lp.end]);
                }
                combined_xml.push_str(&build_absorbed_cells_xml(
                    doc_xml,
                    lead,
                    &absorbed_cells,
                    &plain_opts,
                )?);
                if combined_xml.is_empty() {
                    "<w:p/>".to_string()
                } else {
                    combined_xml
                }
            } else if combined_texts.is_empty() {
                if let (Some(fp), Some(lp)) =
                    (lead.paragraph_spans.first(), lead.paragraph_spans.last())
                {
                    doc_xml[fp.start..lp.end].to_string()
                } else {
                    "<w:p/>".to_string()
                }
            } else if combined_texts.len() == 1 && !lead.text.trim().is_empty() {
                if let (Some(fp), Some(lp)) =
                    (lead.paragraph_spans.first(), lead.paragraph_spans.last())
                {
                    doc_xml[fp.start..lp.end].to_string()
                } else {
                    build_cell_paragraphs_xml(
                        doc_xml,
                        lead,
                        &combined_texts[0],
                        &plain_opts,
                        "",
                        None,
                    )?
                }
            } else {
                let joined = combined_texts.join("\n");
                build_cell_paragraphs_xml(doc_xml, lead, &joined, &plain_opts, "", None)?
            }
        } else {
            let tpl = if let Some(fp) = lead.paragraph_spans.first() {
                extract_para_style_template(fp.slice(doc_xml))
            } else {
                Default::default()
            };
            format!("<w:p>{}</w:p>", tpl.p_pr_xml)
        };

        let tc_pr_xml = render_tc_pr(&tc_pr_children);
        patches.replace(
            lead.span,
            format!("{tc_open_tag}{tc_pr_xml}{paras_xml}</w:tc>"),
        );

        for extra in &intersecting[1..] {
            patches.delete(extra.span);
        }
    }

    Ok(patches.apply(doc_xml)?)
}

fn tc_needs_trailing_para_for_para(
    doc_xml: &str,
    index: &DocumentIndex,
    p: &wordx_span::ParagraphSpan,
) -> bool {
    if !p.in_table {
        return false;
    }
    let (Some(t_idx), Some(r_idx)) = (p.table_idx, p.row_idx) else {
        return false;
    };
    let Some(tbl) = index.tables.get(t_idx) else {
        return false;
    };
    let Ok(rows) = parse_table_structure(doc_xml, tbl.span) else {
        return false;
    };
    let Some(row) = rows.get(r_idx) else {
        return false;
    };
    let Some(cell) = row
        .cells
        .iter()
        .find(|c| c.span.start <= p.span.start && p.span.end <= c.span.end)
    else {
        return false;
    };
    !cell.paragraph_spans.iter().any(|sp| sp.start >= p.span.end)
}

fn extract_tbl_grid_change_xml(grid_xml: &str) -> String {
    let mut reader = Reader::from_str(grid_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut change_start: Option<usize> = None;
    let mut change_depth = 0usize;
    let mut out = String::new();
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(e) => e,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if depth == 2 && e.name().as_ref() == "w:tblGridChange" && change_start.is_none() {
                    change_start = Some(ev_start);
                    change_depth = depth;
                }
            }
            Event::Empty(ref e) => {
                if depth == 1 && e.name().as_ref() == "w:tblGridChange" {
                    out.push_str(&grid_xml[ev_start..ev_end]);
                }
            }
            Event::End(ref e) => {
                if change_depth == depth && e.name().as_ref() == "w:tblGridChange" {
                    if let Some(s) = change_start.take() {
                        out.push_str(&grid_xml[s..ev_end]);
                    }
                    change_depth = 0;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    out
}

fn parse_tbl_grid_col_widths(doc_xml: &str, tbl_span: ByteSpan) -> Vec<u32> {
    let mut reader = Reader::from_str(tbl_span.slice(doc_xml));
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut tbl_depth = 0usize;
    let mut in_grid = false;
    let mut tbl_grid_change_depth = 0usize;
    let mut widths = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth > 0 {
                    continue;
                } else if qn.as_ref() == "w:tbl" {
                    tbl_depth += 1;
                } else if tbl_depth == 1 && qn.as_ref() == "w:tblGrid" && !in_grid {
                    in_grid = true;
                    tbl_grid_change_depth = 0;
                } else if tbl_depth == 1 && in_grid && qn.as_ref() == "w:tblGridChange" {
                    tbl_grid_change_depth += 1;
                } else if tbl_depth == 1
                    && in_grid
                    && tbl_grid_change_depth == 0
                    && qn.as_ref() == "w:gridCol"
                    && let Some(w) =
                        wordx_span::attr_value_strict(e, "w:w").and_then(|v| v.parse::<u32>().ok())
                {
                    widths.push(w);
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                if tbl_depth == 1
                    && in_grid
                    && tbl_grid_change_depth == 0
                    && e.name().as_ref() == "w:gridCol"
                    && let Some(w) =
                        wordx_span::attr_value_strict(e, "w:w").and_then(|v| v.parse::<u32>().ok())
                {
                    widths.push(w);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth > 0 {
                    continue;
                } else if qn.as_ref() == "w:tbl" {
                    tbl_depth = tbl_depth.saturating_sub(1);
                } else if tbl_depth == 1 && in_grid && qn.as_ref() == "w:tblGridChange" {
                    tbl_grid_change_depth = tbl_grid_change_depth.saturating_sub(1);
                } else if tbl_depth == 1
                    && in_grid
                    && tbl_grid_change_depth == 0
                    && qn.as_ref() == "w:tblGrid"
                {
                    break;
                }
            }
            _ => {}
        }
    }
    widths
}

/// Splits a merged cell at logical `(row, col)` in `table_idx`, expanding `<w:gridSpan>`
/// and `<w:vMerge>` back into individual `<w:tc>` cells via `PatchSet`.
pub fn table_split_cell(
    doc_xml: &str,
    table_idx: usize,
    row: usize,
    col: usize,
) -> Result<String, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    let target_row = rows.get(row).ok_or_else(|| {
        ReviewError::Edit(format!(
            "row index {row} out of range (0..{}) in table {table_idx}",
            rows.len()
        ))
    })?;

    let mapped = logical_cells_in_row(target_row);
    let total_cols = mapped.last().map(|(_, e, _)| *e).unwrap_or(0);
    let (col_start, _, target_cell) = mapped
        .into_iter()
        .find(|(s, e, _)| col >= *s && col < *e)
        .ok_or_else(|| {
            ReviewError::Edit(format!(
                "logical col index {col} out of range (0..{total_cols}) in table {table_idx} row {row}"
            ))
        })?;

    if target_cell.grid_span <= 1 && target_cell.v_merge.is_none() {
        return Ok(doc_xml.to_string());
    }

    // Resolve vertical merge block [r_top..=r_bot] at logical column `col_start`.
    let (r_top, r_bot) = if target_cell.v_merge.is_some() {
        let mut top = row;
        while top > 0
            && logical_cells_in_row(&rows[top])
                .into_iter()
                .any(|(s, _, c)| s == col_start && c.v_merge.as_deref() == Some("continue"))
        {
            top -= 1;
        }
        let top_is_restart = logical_cells_in_row(&rows[top])
            .into_iter()
            .any(|(s, _, c)| s == col_start && c.v_merge.as_deref() == Some("restart"));
        if top_is_restart {
            let mut bot = top;
            while bot + 1 < rows.len()
                && logical_cells_in_row(&rows[bot + 1])
                    .into_iter()
                    .any(|(s, _, c)| s == col_start && c.v_merge.as_deref() == Some("continue"))
            {
                bot += 1;
            }
            (top, bot)
        } else {
            (row, row)
        }
    } else {
        (row, row)
    };

    let grid_widths = parse_tbl_grid_col_widths(doc_xml, tbl.span);
    let mut patches = PatchSet::new();

    for r in r_top..=r_bot {
        let Some((_, _, cell)) = logical_cells_in_row(&rows[r])
            .into_iter()
            .find(|(s, _, _)| *s == col_start)
        else {
            continue;
        };

        let span = cell.grid_span.max(1);
        let (tc_open_tag, tc_pr_span, mut tc_pr_children) =
            extract_cell_tc_pr_children(doc_xml, cell)?;
        let orig_w = parse_tc_w_dxa(&tc_pr_children);

        tc_pr_children.retain(|(n, _)| n != "w:gridSpan" && n != "w:vMerge");

        let per_col_widths: Vec<Option<u32>> = (0..span)
            .map(|offset| {
                grid_widths
                    .get(col_start + offset)
                    .copied()
                    .or_else(|| orig_w.map(|w| w / span as u32))
            })
            .collect();

        let mut first_children = tc_pr_children.clone();
        if let Some(w0) = per_col_widths[0] {
            upsert_tc_pr_child(
                &mut first_children,
                "w:tcW",
                format!(r#"<w:tcW w:w="{w0}" w:type="dxa"/>"#),
            );
        }
        let body_start = tc_pr_span
            .map(|s| s.end)
            .unwrap_or(cell.span.start + tc_open_tag.len());
        let body_end = cell.span.end.saturating_sub("</w:tc>".len());
        let first_paras = if cell.has_nested_table
            && cell.span.slice(doc_xml).ends_with("</w:tc>")
            && body_start <= body_end
            && !doc_xml[body_start..body_end].trim().is_empty()
        {
            doc_xml[body_start..body_end].to_string()
        } else if let (Some(fp), Some(lp)) =
            (cell.paragraph_spans.first(), cell.paragraph_spans.last())
        {
            doc_xml[fp.start..lp.end].to_string()
        } else {
            "<w:p/>".to_string()
        };

        let mut rebuilt = format!(
            "{tc_open_tag}{}{first_paras}</w:tc>",
            render_tc_pr(&first_children)
        );

        let tpl = if let Some(fp) = cell.paragraph_spans.first() {
            extract_para_style_template(fp.slice(doc_xml))
        } else {
            Default::default()
        };
        let empty_para = format!("<w:p>{}</w:p>", tpl.p_pr_xml);

        for w_opt in per_col_widths.iter().skip(1) {
            let mut sib_children = tc_pr_children.clone();
            if let Some(wk) = w_opt {
                upsert_tc_pr_child(
                    &mut sib_children,
                    "w:tcW",
                    format!(r#"<w:tcW w:w="{wk}" w:type="dxa"/>"#),
                );
            }
            rebuilt.push_str(&format!(
                "<w:tc>{}{empty_para}</w:tc>",
                render_tc_pr(&sib_children)
            ));
        }

        patches.replace(cell.span, rebuilt);
    }

    Ok(patches.apply(doc_xml)?)
}

/// Appends column-width synchronization patches for `table_idx` into `patches` without
/// reparsing `doc_xml`, resolving percentage widths against the enclosing section's usable width.
pub fn table_set_col_widths_in_section_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    widths_twips_or_pct: &[u32],
    is_percent: bool,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    let usable_w = section_usable_width_twips_for_table_with_index(doc_xml, index, table_idx);
    table_set_col_widths_into_patches(
        doc_xml,
        index,
        table_idx,
        widths_twips_or_pct,
        is_percent,
        usable_w,
        patches,
    )
}

/// Synchronizes `<w:tblGrid><w:gridCol w:w="..."/></w:tblGrid>` and every row's
/// `<w:tcPr><w:tcW w:w="..." w:type="dxa"/></w:tcPr>` (respecting `<w:gridSpan>`)
/// in `table_idx`, resolving percentage widths against the enclosing section's
/// usable content width (`page_w - margin_left - margin_right - gutter`).
pub fn table_set_col_widths_in_section(
    doc_xml: &str,
    table_idx: usize,
    widths_twips_or_pct: &[u32],
    is_percent: bool,
) -> Result<String, ReviewError> {
    let usable_w = section_usable_width_twips_for_table(doc_xml, table_idx);
    table_set_col_widths(
        doc_xml,
        table_idx,
        widths_twips_or_pct,
        is_percent,
        usable_w,
    )
}

/// Appends column-width synchronization patches for `table_idx` into `patches` without
/// reparsing `doc_xml`.
pub fn table_set_col_widths_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    table_idx: usize,
    widths_twips_or_pct: &[u32],
    is_percent: bool,
    page_content_width_twips: u32,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    if widths_twips_or_pct.is_empty() {
        return Err(ReviewError::Edit(
            "column widths list cannot be empty".to_string(),
        ));
    }

    let mut is_full_width_pct = false;
    let col_widths: Vec<u32> = if is_percent {
        if page_content_width_twips == 0 {
            return Err(ReviewError::Edit(
                "page_content_width_twips must be > 0 when is_percent is true".to_string(),
            ));
        }
        let pct_sum: u32 = widths_twips_or_pct.iter().sum();
        if pct_sum == 0 {
            return Err(ReviewError::Edit(
                "column width percentages must sum to > 0".to_string(),
            ));
        }
        let mut twips: Vec<u32> = widths_twips_or_pct
            .iter()
            .map(|&p| ((page_content_width_twips as u64 * p as u64) / 100) as u32)
            .collect();
        if pct_sum == 100 {
            is_full_width_pct = true;
            let assigned: u32 = twips.iter().sum();
            if let Some(last) = twips.last_mut() {
                *last += page_content_width_twips.saturating_sub(assigned);
            }
        }
        twips
    } else {
        widths_twips_or_pct.to_vec()
    };

    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    for row in &rows {
        let row_cols: usize = row.cells.iter().map(|c| c.grid_span.max(1)).sum();
        if row_cols != col_widths.len() {
            return Err(ReviewError::Edit(format!(
                "table {table_idx} row {} has {row_cols} logical columns, expected {}",
                row.row_idx,
                col_widths.len()
            )));
        }
    }

    // Locate <w:tblPr> and <w:tblGrid> at tbl_depth == 1 via guarded scanner.
    let TablePrSlots {
        tbl_open_end,
        tbl_pr_span,
        tbl_grid_span,
        ..
    } = scan_table_pr_slots(doc_xml, tbl.span, false)?;

    let mut local_patches = PatchSet::new();
    let patches_out = patches;
    let patches = &mut local_patches;
    let total_width: u32 = col_widths.iter().sum();
    let mut tbl_children = if let Some(sp) = tbl_pr_span {
        parse_raw_children(sp.slice(doc_xml))?.1
    } else {
        Vec::new()
    };
    upsert_ranked_child(
        &mut tbl_children,
        "w:tblW",
        format!(r#"<w:tblW w:w="{total_width}" w:type="dxa"/>"#),
        tbl_pr_child_rank,
    );
    if is_full_width_pct {
        ensure_centered_if_unaligned(&mut tbl_children);
    }
    let new_tbl_pr = render_pr_container("w:tblPr", &tbl_children);

    let grid_cols: String = col_widths
        .iter()
        .map(|w| format!(r#"<w:gridCol w:w="{w}"/>"#))
        .collect();
    let preserved_grid_change = tbl_grid_span
        .map(|gs| extract_tbl_grid_change_xml(gs.slice(doc_xml)))
        .unwrap_or_default();
    let new_grid = format!("<w:tblGrid>{grid_cols}{preserved_grid_change}</w:tblGrid>");
    match (tbl_pr_span, tbl_grid_span) {
        (Some(pr_sp), Some(gs)) => {
            patches.replace(pr_sp, new_tbl_pr);
            patches.replace(gs, new_grid);
        }
        (Some(pr_sp), None) => {
            patches.replace(pr_sp, new_tbl_pr);
            patches.insert_at(pr_sp.end, new_grid);
        }
        (None, Some(gs)) => {
            if let Some(open_end) = tbl_open_end {
                patches.insert_at(open_end, new_tbl_pr);
            }
            patches.replace(gs, new_grid);
        }
        (None, None) => {
            if let Some(open_end) = tbl_open_end {
                patches.insert_at(open_end, format!("{new_tbl_pr}{new_grid}"));
            }
        }
    }

    for row in &rows {
        for (start_c, end_c, cell) in logical_cells_in_row(row) {
            let cell_w: u32 = col_widths[start_c..end_c].iter().sum();
            let (tc_open_tag, tc_pr_span, mut tc_pr_children) =
                extract_cell_tc_pr_children(doc_xml, cell)?;
            upsert_tc_pr_child(
                &mut tc_pr_children,
                "w:tcW",
                format!(r#"<w:tcW w:w="{cell_w}" w:type="dxa"/>"#),
            );
            let rebuilt_tc_pr = render_tc_pr(&tc_pr_children);
            if let Some(sp) = tc_pr_span {
                patches.replace(sp, rebuilt_tc_pr);
            } else {
                let tc_open_end = cell.span.start + tc_open_tag.len();
                patches.insert_at(tc_open_end, rebuilt_tc_pr);
            }
        }
    }

    patches_out.extend(local_patches);
    Ok(())
}

/// Synchronizes `<w:tblGrid><w:gridCol w:w="..."/></w:tblGrid>` and every row's
/// `<w:tcPr><w:tcW w:w="..." w:type="dxa"/></w:tcPr>` (respecting `<w:gridSpan>`)
/// in `table_idx` using `PatchSet`.
pub fn table_set_col_widths(
    doc_xml: &str,
    table_idx: usize,
    widths_twips_or_pct: &[u32],
    is_percent: bool,
    page_content_width_twips: u32,
) -> Result<String, ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let mut patches = PatchSet::new();
    table_set_col_widths_into_patches(
        doc_xml,
        &index,
        table_idx,
        widths_twips_or_pct,
        is_percent,
        page_content_width_twips,
        &mut patches,
    )?;
    Ok(patches.apply(doc_xml)?)
}

/// Appends checkbox toggle patches into `patches` and advances `next_rev_id`
/// without immediately applying `patches` to `doc_xml`.
///
/// Returns `(report, needs_math_ns)`.
pub fn toggle_checkbox_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    label: &str,
    checked: bool,
    opts: &EditOptions,
    patches: &mut PatchSet,
    next_rev_id: &mut u64,
) -> Result<(EditReport, bool), ReviewError> {
    if let Some(rep) =
        try_toggle_w14_checkbox_into_patches(doc_xml, index, label, checked, opts, patches)?
    {
        return Ok((rep, false));
    }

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
    let Some(label_pos) = text.find(label) else {
        return Err(ReviewError::Edit(format!(
            "label '{label}' not found in paragraph p{p_idx}"
        )));
    };
    let before = &text[..label_pos];

    let target_box = if checked { '□' } else { '☑' };
    let new_box = if checked { '☑' } else { '□' };

    if let Some(box_pos) = before.rfind(target_box) {
        let snippet = &text[box_pos..label_pos + label.len()];
        let replaced = format!("{new_box}{}", &snippet[target_box.len_utf8()..]);
        let mut plain_opts = opts.clone();
        plain_opts.mode = crate::rich::RichMode::Plain;
        let rt_opts = crate::edit::ReplaceTextOptions {
            base: plain_opts,
            include_sdt: false,
            preserve_vert_align: false,
        };
        let (rep, needs_math_ns) = crate::edit::edit_replace_text_into_patches(
            doc_xml,
            index,
            &ParaSelector::Index(p_idx),
            snippet,
            &replaced,
            false,
            &rt_opts,
            patches,
            next_rev_id,
        )?;
        return Ok((rep.base, needs_math_ns));
    }

    // Already in desired state?
    if before.rfind(new_box).is_some() {
        return Ok((
            EditReport {
                action: "checkbox".to_string(),
                para_idx: p_idx,
                replacements: 0,
                track_changes: opts.track_changes,
            },
            false,
        ));
    }

    Err(ReviewError::Edit(format!(
        "could not locate checkbox immediately preceding '{label}' in p{p_idx}"
    )))
}

/// Toggles either a modern Word `<w:sdt>` `<w14:checkbox>` content control OR a
/// Unicode checkbox (`□` U+2610 / `☑` U+2611) matching `label`.
pub fn toggle_checkbox(
    doc_xml: &str,
    index: &DocumentIndex,
    label: &str,
    checked: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let mut patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let (rep, needs_math_ns) = toggle_checkbox_into_patches(
        doc_xml,
        index,
        label,
        checked,
        opts,
        &mut patches,
        &mut next_rev_id,
    )?;
    if patches.is_empty() {
        return Ok((doc_xml.to_string(), rep));
    }
    let updated = patches.apply(doc_xml)?;
    let updated = if needs_math_ns || (rep.action == "replace_text" && updated.contains("<m:oMath"))
    {
        ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI)?
    } else {
        updated
    };
    Ok((updated, rep))
}

struct SdtCheckboxMatch {
    para_idx: usize,
    checked_span: Option<ByteSpan>,
    checkbox_span: Option<ByteSpan>,
    content_text_span: Option<ByteSpan>,
    content_text_is_empty_tag: bool,
}

struct ParaSdtCheckbox {
    checked_span: Option<ByteSpan>,
    checkbox_span: Option<ByteSpan>,
    content_t_span: Option<ByteSpan>,
    content_t_is_empty: bool,
    alias_or_tag_matches: bool,
    text_start: usize,
    text_end: usize,
}

fn try_toggle_w14_checkbox_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    label: &str,
    checked: bool,
    opts: &EditOptions,
    patches: &mut PatchSet,
) -> Result<Option<EditReport>, ReviewError> {
    let mut matches: Vec<SdtCheckboxMatch> = Vec::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let p_xml = para.span.slice(doc_xml);
        if !p_xml.contains("checkbox") {
            continue;
        }
        let mut reader = Reader::from_str(p_xml);
        reader.config_mut().trim_text(false);

        let mut fallback_depth = 0usize;
        let mut del_depth = 0usize;
        let mut visible_text = String::new();
        let mut para_sdts: Vec<ParaSdtCheckbox> = Vec::new();

        let mut sdt_depth = 0usize;
        let mut in_sdt_pr = false;
        let mut in_sdt_content = false;
        let mut has_checkbox = false;
        let mut alias_or_tag_matches = false;
        let mut sdt_text_start = 0usize;
        let mut checked_start: Option<usize> = None;
        let mut checked_span: Option<ByteSpan> = None;
        let mut checkbox_start: Option<usize> = None;
        let mut checkbox_span: Option<ByteSpan> = None;
        let mut content_t_span: Option<ByteSpan> = None;
        let mut content_t_is_empty = false;
        let mut in_t = false;
        let mut t_text_start = 0usize;

        loop {
            let ev_start = reader.buffer_position() as usize;
            let ev = reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?;
            let ev_end = reader.buffer_position() as usize;

            match ev {
                Event::Eof => break,
                Event::Start(ref e) => {
                    let qname = e.name();
                    let qn = qname.as_ref();
                    if qn == "mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }
                    if qn == "w:del" || qn == "w:moveFrom" {
                        del_depth += 1;
                        continue;
                    }
                    if del_depth > 0 {
                        continue;
                    }
                    match qn {
                        "w:sdt" => {
                            if sdt_depth == 0 {
                                in_sdt_pr = false;
                                in_sdt_content = false;
                                has_checkbox = false;
                                alias_or_tag_matches = false;
                                sdt_text_start = visible_text.len();
                                checked_start = None;
                                checked_span = None;
                                checkbox_start = None;
                                checkbox_span = None;
                                content_t_span = None;
                                content_t_is_empty = false;
                            }
                            sdt_depth += 1;
                        }
                        "w:sdtPr" if sdt_depth == 1 && !in_sdt_content => {
                            in_sdt_pr = true;
                        }
                        "w:sdtContent" if sdt_depth == 1 => {
                            in_sdt_content = true;
                        }
                        "w14:checkbox" if sdt_depth == 1 && in_sdt_pr => {
                            has_checkbox = true;
                            checkbox_start = Some(ev_start);
                        }
                        "w14:checked" if sdt_depth == 1 && in_sdt_pr => {
                            checked_start = Some(ev_start);
                        }
                        "w:alias" | "w:tag" if sdt_depth == 1 && in_sdt_pr => {
                            if wordx_span::attr_value_strict(e, "w:val")
                                .is_some_and(|v| v.contains(label))
                            {
                                alias_or_tag_matches = true;
                            }
                        }
                        "w:t" => {
                            in_t = true;
                            t_text_start = ev_end;
                        }
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth > 0 || del_depth > 0 {
                        continue;
                    }
                    let qname = e.name();
                    match qname.as_ref() {
                        "w14:checkbox" if sdt_depth == 1 && in_sdt_pr => {
                            has_checkbox = true;
                            checkbox_span = Some(ByteSpan {
                                start: para.span.start + ev_start,
                                end: para.span.start + ev_end,
                            });
                        }
                        "w14:checked" if sdt_depth == 1 && in_sdt_pr => {
                            checked_span = Some(ByteSpan {
                                start: para.span.start + ev_start,
                                end: para.span.start + ev_end,
                            });
                        }
                        "w:alias" | "w:tag" if sdt_depth == 1 && in_sdt_pr => {
                            if wordx_span::attr_value_strict(e, "w:val")
                                .is_some_and(|v| v.contains(label))
                            {
                                alias_or_tag_matches = true;
                            }
                        }
                        "w:t" if sdt_depth == 1 && in_sdt_content && content_t_span.is_none() => {
                            content_t_span = Some(ByteSpan {
                                start: para.span.start + ev_start,
                                end: para.span.start + ev_end,
                            });
                            content_t_is_empty = true;
                        }
                        "w:tab" => visible_text.push('\t'),
                        _ => {}
                    }
                }
                Event::Text(ref t) if in_t && fallback_depth == 0 && del_depth == 0 => {
                    visible_text.push_str(&t.xml10_content());
                }
                Event::GeneralRef(ref g) if in_t && fallback_depth == 0 && del_depth == 0 => {
                    if let Ok(decoded) = wordx_span::decode_general_ref(g) {
                        visible_text.push_str(&decoded);
                    }
                }
                Event::End(ref e) => {
                    let qname = e.name();
                    let qn = qname.as_ref();
                    if qn == "mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }
                    if qn == "w:del" || qn == "w:moveFrom" {
                        del_depth = del_depth.saturating_sub(1);
                        continue;
                    }
                    if del_depth > 0 {
                        continue;
                    }
                    match qn {
                        "w:t" if in_t => {
                            in_t = false;
                            if sdt_depth == 1 && in_sdt_content && content_t_span.is_none() {
                                content_t_span = Some(ByteSpan {
                                    start: para.span.start + t_text_start,
                                    end: para.span.start + ev_start,
                                });
                                content_t_is_empty = false;
                            }
                        }
                        "w14:checked" if sdt_depth == 1 && in_sdt_pr => {
                            if let Some(cs) = checked_start.take() {
                                checked_span = Some(ByteSpan {
                                    start: para.span.start + cs,
                                    end: para.span.start + ev_end,
                                });
                            }
                        }
                        "w14:checkbox" if sdt_depth == 1 && in_sdt_pr => {
                            if let Some(cbs) = checkbox_start.take() {
                                checkbox_span = Some(ByteSpan {
                                    start: para.span.start + cbs,
                                    end: para.span.start + ev_end,
                                });
                            }
                        }
                        "w:sdtPr" if sdt_depth == 1 => {
                            in_sdt_pr = false;
                        }
                        "w:sdtContent" if sdt_depth == 1 => {
                            in_sdt_content = false;
                        }
                        "w:sdt" if sdt_depth > 0 => {
                            sdt_depth -= 1;
                            if sdt_depth == 0
                                && has_checkbox
                                && (checked_span.is_some() || checkbox_span.is_some())
                            {
                                para_sdts.push(ParaSdtCheckbox {
                                    checked_span: checked_span.take(),
                                    checkbox_span: checkbox_span.take(),
                                    content_t_span: content_t_span.take(),
                                    content_t_is_empty,
                                    alias_or_tag_matches,
                                    text_start: sdt_text_start,
                                    text_end: visible_text.len(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        if para_sdts.is_empty() {
            continue;
        }

        let alias_hits: Vec<ParaSdtCheckbox> = para_sdts
            .iter()
            .filter(|s| s.alias_or_tag_matches)
            .map(|s| ParaSdtCheckbox {
                checked_span: s.checked_span,
                checkbox_span: s.checkbox_span,
                content_t_span: s.content_t_span,
                content_t_is_empty: s.content_t_is_empty,
                alias_or_tag_matches: s.alias_or_tag_matches,
                text_start: s.text_start,
                text_end: s.text_end,
            })
            .collect();

        if !alias_hits.is_empty() {
            for s in alias_hits {
                matches.push(SdtCheckboxMatch {
                    para_idx: p_idx,
                    checked_span: s.checked_span,
                    checkbox_span: s.checkbox_span,
                    content_text_span: s.content_t_span,
                    content_text_is_empty_tag: s.content_t_is_empty,
                });
            }
            continue;
        }

        let Some(label_pos) = visible_text.find(label) else {
            continue;
        };
        let before = &visible_text[..label_pos];
        let box_chars = ['\u{2610}', '\u{2611}', '\u{2612}', '\u{25A1}'];
        let has_outside_box = visible_text.char_indices().any(|(idx, ch)| {
            box_chars.contains(&ch)
                && !para_sdts
                    .iter()
                    .any(|s| idx >= s.text_start && idx < s.text_end)
        });
        if let Some(box_pos) = before.rfind(box_chars) {
            if let Some(hit) = para_sdts
                .iter()
                .find(|s| box_pos >= s.text_start && box_pos < s.text_end)
            {
                matches.push(SdtCheckboxMatch {
                    para_idx: p_idx,
                    checked_span: hit.checked_span,
                    checkbox_span: hit.checkbox_span,
                    content_text_span: hit.content_t_span,
                    content_text_is_empty_tag: hit.content_t_is_empty,
                });
            }
        } else if let Some(hit) = para_sdts
            .iter()
            .find(|s| label_pos >= s.text_start && label_pos < s.text_end)
            .or_else(|| (para_sdts.len() == 1 && !has_outside_box).then(|| &para_sdts[0]))
        {
            matches.push(SdtCheckboxMatch {
                para_idx: p_idx,
                checked_span: hit.checked_span,
                checkbox_span: hit.checkbox_span,
                content_text_span: hit.content_t_span,
                content_text_is_empty_tag: hit.content_t_is_empty,
            });
        }
    }

    if matches.is_empty() {
        return Ok(None);
    }
    if matches.len() > 1 {
        let pids: Vec<usize> = matches.iter().map(|m| m.para_idx).collect();
        return Err(ReviewError::Edit(format!(
            "label '{label}' matched multiple w14:checkbox controls (paragraphs {pids:?}); pass a more specific label"
        )));
    }

    let m = &matches[0];
    let new_val = if checked { "1" } else { "0" };
    let new_glyph = if checked { "\u{2612}" } else { "\u{2610}" };

    if let Some(cs) = m.checked_span {
        patches.replace(cs, format!(r#"<w14:checked w14:val="{new_val}"/>"#));
    } else if let Some(cb_span) = m.checkbox_span {
        let raw_cb = cb_span.slice(doc_xml);
        if let Some(prefix) = raw_cb.trim_end().strip_suffix("/>") {
            patches.replace(
                cb_span,
                format!(r#"{prefix}><w14:checked w14:val="{new_val}"/></w14:checkbox>"#),
            );
        } else if let Some(open_end_rel) = raw_cb.find('>') {
            patches.insert_at(
                cb_span.start + open_end_rel + 1,
                format!(r#"<w14:checked w14:val="{new_val}"/>"#),
            );
        }
    }
    if let Some(t_span) = m.content_text_span {
        if m.content_text_is_empty_tag {
            patches.replace(t_span, format!("<w:t>{new_glyph}</w:t>"));
        } else {
            patches.replace(t_span, new_glyph);
        }
    }

    Ok(Some(EditReport {
        action: "w14_checkbox".to_string(),
        para_idx: m.para_idx,
        replacements: 1,
        track_changes: opts.track_changes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RichMode;
    use crate::edit::edit_replace_text;

    #[test]
    fn toggles_w14_checkbox_sdt_control() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p>"#,
            r#"<w:sdt><w:sdtPr><w:alias w:val="Consent"/><w14:checkbox><w14:checked w14:val="0"/></w14:checkbox></w:sdtPr>"#,
            r#"<w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"<w:r><w:t> Consent</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Tester".into(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (out, rep) = toggle_checkbox(doc, &idx, "Consent", true, &opts).unwrap();
        assert_eq!(rep.action, "w14_checkbox");
        assert!(out.contains(r#"w14:val="1""#));
        assert!(out.contains("☒"));
    }

    #[test]
    fn table_set_cell_resolves_logical_columns_with_grid_span() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Span2</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="1000"/></w:tcPr><w:p><w:r><w:t>Col2</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Tester".into(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (out, _) = table_set_cell(doc, &idx, 0, 0, 2, "UpdatedCol2", &opts).unwrap();
        let idx2 = DocumentIndex::parse(&out).unwrap();
        let rows = parse_table_structure(&out, idx2.tables[0].span).unwrap();
        assert_eq!(rows[0].cells[0].text, "Span2");
        assert_eq!(rows[0].cells[1].text, "UpdatedCol2");

        // Logical col 1 falls inside the gridSpan=2 first cell.
        let (out2, _) = table_set_cell(&out, &idx2, 0, 0, 1, "UpdatedSpan", &opts).unwrap();
        let idx3 = DocumentIndex::parse(&out2).unwrap();
        let rows3 = parse_table_structure(&out2, idx3.tables[0].span).unwrap();
        assert_eq!(rows3[0].cells[0].text, "UpdatedSpan");

        // Logical col 3 is out of bounds.
        assert!(table_set_cell(&out2, &idx3, 0, 0, 3, "OOB", &opts).is_err());
    }

    #[test]
    fn table_insert_and_delete_row_work_cleanly() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="1500"/></w:tcPr><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="1500"/></w:tcPr><w:p><w:r><w:t>R1C1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R1C2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let opts = EditOptions {
            track_changes: false,
            author: "Tester".into(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (d1, rep1) =
            table_insert_row(doc, 0, 1, &["Mid1".into(), "Mid2".into()], &opts).unwrap();
        assert_eq!(rep1.action, "table_insert_row");
        let idx1 = DocumentIndex::parse(&d1).unwrap();
        let rows1 = parse_table_structure(&d1, idx1.tables[0].span).unwrap();
        assert_eq!(rows1.len(), 3);
        assert_eq!(rows1[0].cells[0].text, "H1");
        assert_eq!(rows1[1].cells[0].text, "Mid1");
        assert_eq!(rows1[2].cells[0].text, "R1C1");
        assert!(d1.contains(r#"<w:tcW w:w="1500"/>"#));

        let (d2, rep2) = table_delete_row(&d1, 0, 1).unwrap();
        assert_eq!(rep2.action, "table_delete_row");
        let idx2 = DocumentIndex::parse(&d2).unwrap();
        let rows2 = parse_table_structure(&d2, idx2.tables[0].span).unwrap();
        assert_eq!(rows2.len(), 2);
        assert_eq!(rows2[0].cells[0].text, "H1");
        assert_eq!(rows2[1].cells[0].text, "R1C1");
    }

    #[test]
    fn table_style_three_line_applies_academic_borders_and_preserves_widths_and_content() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="8000" w:type="dxa"/><w:tblBorders><w:top w:val="single" w:sz="4"/><w:insideV w:val="single" w:sz="4"/></w:tblBorders><w:tblLook w:val="04A0"/></w:tblPr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/><w:tcBorders><w:left w:val="single" w:sz="4"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/><w:tcBorders><w:bottom w:val="single" w:sz="4"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Mean</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>1.23</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>SD</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>0.45</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let (out, rep) = table_style_three_line(doc, 0).unwrap();
        assert_eq!(rep.action, "table_style_three_line");
        assert!(out.contains(r#"<w:tblW w:w="8000" w:type="dxa"/>"#));
        assert!(out.contains(r#"<w:tcW w:w="4000"/>"#));
        assert!(out.contains(r#"<w:tblLook w:val="04A0"/>"#));
        assert!(out.contains(r#"<w:top w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#));
        assert!(out.contains(r#"<w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#));
        assert!(out.contains(r#"<w:bottom w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#));
        assert!(out.contains(r#"<w:insideV w:val="none"/>"#));
        assert!(!out.contains(r#"w:sz="4""#));

        let idx = DocumentIndex::parse(&out).unwrap();
        let rows = parse_table_structure(&out, idx.tables[0].span).unwrap();
        assert_eq!(rows[0].cells[0].text, "Metric");
        assert_eq!(rows[1].cells[1].text, "1.23");
        assert_eq!(rows[2].cells[0].text, "SD");
    }

    #[test]
    fn table_merge_split_and_set_col_widths_round_trip() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>C1</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A2</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B2</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>C2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );

        // Merge 2x2 block (0,0)..=(1,1)
        let merged = table_merge_cells(doc, 0, 0, 0, 1, 1).unwrap();
        let idx_m = DocumentIndex::parse(&merged).unwrap();
        let rows_m = parse_table_structure(&merged, idx_m.tables[0].span).unwrap();
        assert_eq!(rows_m[0].cells.len(), 2);
        assert_eq!(rows_m[0].cells[0].grid_span, 2);
        assert_eq!(rows_m[0].cells[0].v_merge.as_deref(), Some("restart"));
        assert!(rows_m[0].cells[0].text.contains("A1"));
        assert!(rows_m[0].cells[0].text.contains("B2"));
        assert_eq!(rows_m[1].cells.len(), 2);
        assert_eq!(rows_m[1].cells[0].grid_span, 2);
        assert_eq!(rows_m[1].cells[0].v_merge.as_deref(), Some("continue"));

        // Set column widths in percentage (20%, 30%, 50% of 9000 -> 1800, 2700, 4500)
        // Row 0's gridSpan=2 cell should get 1800 + 2700 = 4500.
        let resized = table_set_col_widths(&merged, 0, &[20, 30, 50], true, 9000).unwrap();
        assert!(resized.contains(r#"<w:gridCol w:w="1800"/>"#));
        assert!(resized.contains(r#"<w:gridCol w:w="2700"/>"#));
        assert!(resized.contains(r#"<w:gridCol w:w="4500"/>"#));
        assert!(resized.contains(r#"<w:tcW w:w="4500" w:type="dxa"/>"#));

        // Split the merged 2x2 block back into 3x2 individual cells
        let split = table_split_cell(&resized, 0, 0, 1).unwrap();
        let idx_s = DocumentIndex::parse(&split).unwrap();
        let rows_s = parse_table_structure(&split, idx_s.tables[0].span).unwrap();
        assert_eq!(rows_s[0].cells.len(), 3);
        assert_eq!(rows_s[1].cells.len(), 3);
        assert!(rows_s.iter().all(|r| {
            r.cells
                .iter()
                .all(|c| c.grid_span == 1 && c.v_merge.is_none())
        }));
    }

    #[test]
    fn table_props_enforces_tbl_header_contiguity_cant_split_shading_valign_and_margins() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="8000" w:type="dxa"/><w:tblLook w:val="04A0"/></w:tblPr>"#,
            r#"<w:tr><w:trPr><w:trHeight w:val="400"/></w:trPr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/><w:tcBorders><w:top w:val="none"/></w:tcBorders><w:tcMar><w:top w:w="60"/></w:tcMar></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );

        // Reject non-contiguous tblHeader on row 1 when row 0 is not a header.
        let non_contig = table_set_props(
            doc,
            0,
            &TablePropsSpec {
                rows: Some(vec![1]),
                tbl_header: Some(true),
                ..Default::default()
            },
        );
        assert!(non_contig.is_err());

        // Enable tblHeader on rows 0..=1, cantSplit on all rows, shading on row 0, vAlign center, and tblCellMar.
        let (d1, _) = table_set_props(
            doc,
            0,
            &TablePropsSpec {
                rows: Some(vec![0, 1]),
                tbl_header: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(d1.contains("<w:tblHeader/>"));

        // Reject disabling row 0 while row 1 remains a header row (orphaned row 1).
        let orphan_err = table_set_props(
            &d1,
            0,
            &TablePropsSpec {
                rows: Some(vec![0]),
                tbl_header: Some(false),
                ..Default::default()
            },
        );
        assert!(orphan_err.is_err());

        // Disable row 1 cleanly -> leaves row 0 as contiguous header, then enable cantSplit on all rows.
        let (d2_hdr, _) = table_set_props(
            &d1,
            0,
            &TablePropsSpec {
                rows: Some(vec![1]),
                tbl_header: Some(false),
                cell_margins: Some(CellMarginsSpec {
                    top: Some(80),
                    bottom: Some(80),
                    left: Some(120),
                    right: Some(120),
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let (d2, _) = table_set_props(
            &d2_hdr,
            0,
            &TablePropsSpec {
                cant_split: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        // Verify CT_TrPr order on row 0: cantSplit < trHeight < tblHeader
        assert!(d2.find("<w:cantSplit/>").unwrap() < d2.find("<w:trHeight").unwrap());
        assert!(d2.find("<w:trHeight").unwrap() < d2.find("<w:tblHeader/>").unwrap());
        // Verify CT_TblPr order: tblW < tblCellMar < tblLook
        assert!(d2.find("<w:tblW").unwrap() < d2.find("<w:tblCellMar>").unwrap());
        assert!(d2.find("<w:tblCellMar>").unwrap() < d2.find("<w:tblLook").unwrap());

        // Set shading + vAlign on row 1 col 0 and verify CT_TcPr order: tcBorders < shd < tcMar < vAlign
        let (d3, _) = table_set_props(
            &d2,
            0,
            &TablePropsSpec {
                rows: Some(vec![1]),
                cols: Some(vec![0]),
                shading: Some(Some("#eef4fa".to_string())),
                v_align: Some(CellVAlign::Center),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(d3.contains(r#"<w:shd w:val="clear" w:color="auto" w:fill="EEF4FA"/>"#));
        assert!(d3.contains(r#"<w:vAlign w:val="center"/>"#));
        assert!(d3.find("<w:tcBorders>").unwrap() < d3.find(r#"w:fill="EEF4FA""#).unwrap());
        assert!(d3.find(r#"w:fill="EEF4FA""#).unwrap() < d3.find("<w:tcMar>").unwrap());
        assert!(d3.find("<w:tcMar>").unwrap() < d3.find(r#"<w:vAlign w:val="center"/>"#).unwrap());

        // Remove shading with "none".
        let (d4, _) = table_set_props(
            &d3,
            0,
            &TablePropsSpec {
                rows: Some(vec![1]),
                cols: Some(vec![0]),
                shading: Some(Some("none".to_string())),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!d4.contains("EEF4FA"));
        assert!(d4.contains(r#"<w:vAlign w:val="center"/>"#));

        // Verify three-line with opt-outs omits tblHeader/cantSplit when disabled, and includes by default.
        let (tl_default, _) = table_style_three_line(doc, 0).unwrap();
        assert!(tl_default.contains("<w:tblHeader/>"));
        assert!(tl_default.contains("<w:cantSplit/>"));

        let (tl_opt_out, _) = table_style_three_line_with_opts(doc, 0, false, false).unwrap();
        assert!(!tl_opt_out.contains("<w:tblHeader/>"));
        assert!(!tl_opt_out.contains("<w:cantSplit/>"));
    }

    #[test]
    fn nested_table_cells_are_preserved_across_set_cell_append_row_merge_and_split() {
        let inner_tbl = concat!(
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="1500" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>InnerA</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="1500" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>InnerB</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
        );
        let doc = format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:tbl><w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>OuterBefore</w:t></w:r></w:p>{inner_tbl}<w:p><w:r><w:t>OuterAfter</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Right0</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Left1</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Right1</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"</w:tbl><w:sectPr/></w:body></w:document>"#,
            ),
            inner_tbl = inner_tbl
        );
        let plain_opts = EditOptions {
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
            mode: crate::rich::RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        // 1. table_set_cell on outer cell (0,0) preserves nested <w:tbl> and trailing outer <w:p> verbatim.
        let idx0 = DocumentIndex::parse(&doc).unwrap();
        let (d1, _) = table_set_cell(&doc, &idx0, 0, 0, 0, "UpdatedOuter", &plain_opts).unwrap();
        assert!(d1.contains(inner_tbl));
        assert!(d1.contains("UpdatedOuter"));
        assert!(d1.contains("OuterAfter"));
        let idx1 = DocumentIndex::parse(&d1).unwrap();
        assert_eq!(idx1.tables.len(), 2);
        let inner1 = parse_table_structure(&d1, idx1.tables[1].span).unwrap();
        assert_eq!(inner1[0].cells[0].text, "InnerA");
        assert_eq!(inner1[0].cells[1].text, "InnerB");

        // 2. table_append_row on outer table clones row cleanly without duplicating inner <w:tbl>.
        let (d2, _) = table_append_row(
            &d1,
            &idx1,
            0,
            &["NewLeft".to_string(), "NewRight".to_string()],
            &plain_opts,
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&d2).unwrap();
        assert_eq!(idx2.tables.len(), 2);
        assert_eq!(idx2.tables[0].rows, 3);
        let outer2 = parse_table_structure(&d2, idx2.tables[0].span).unwrap();
        assert!(outer2[0].cells[0].has_nested_table);
        assert!(!outer2[2].cells[0].has_nested_table);
        assert_eq!(outer2[2].cells[0].text, "NewLeft");

        // 3. table_merge_cells on (0,0)..=(0,1) preserves top-left nested <w:tbl>.
        let merged = table_merge_cells(&d2, 0, 0, 0, 0, 1).unwrap();
        assert!(merged.contains(inner_tbl));
        assert!(merged.contains("Right0"));

        // 4. table_split_cell restores 2 outer cells while preserving nested <w:tbl>.
        let split = table_split_cell(&merged, 0, 0, 0).unwrap();
        assert!(split.contains(inner_tbl));
        let idx_split = DocumentIndex::parse(&split).unwrap();
        let outer_split = parse_table_structure(&split, idx_split.tables[0].span).unwrap();
        assert_eq!(outer_split[0].cells.len(), 2);
        assert!(outer_split[0].cells[0].has_nested_table);

        // 5. Refuse merging when an absorbed (non-top-left) cell contains a nested <w:tbl>.
        let absorbed_nested_doc = format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:tbl><w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>Before</w:t></w:r></w:p>{inner_tbl}<w:p/></w:tc>"#,
                r#"</w:tr></w:tbl><w:sectPr/></w:body></w:document>"#,
            ),
            inner_tbl = inner_tbl
        );
        assert!(table_merge_cells(&absorbed_nested_doc, 0, 0, 0, 0, 1).is_err());

        // 6. Direct edit on inner table (table_idx = 1) succeeds cleanly.
        let (inner_edited, _) =
            table_set_cell(&d1, &idx1, 1, 0, 1, "InnerBUpdated", &plain_opts).unwrap();
        let idx_ie = DocumentIndex::parse(&inner_edited).unwrap();
        assert_eq!(
            parse_table_structure(&inner_edited, idx_ie.tables[1].span).unwrap()[0].cells[1].text,
            "InnerBUpdated"
        );
    }

    #[test]
    fn table_delete_row_guards_citations_unless_allowed() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Study</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Lee, 2022)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );

        let err = table_delete_row(doc, 0, 1).unwrap_err();
        assert!(err.to_string().contains("managed citation fields"));

        let (updated, rep) = table_delete_row_with_opts(doc, 0, 1, true).unwrap();
        assert_eq!(rep.action, "table_delete_row");
        assert!(!updated.contains("ADDIN EN.CITE"));
    }

    #[test]
    fn table_presets_and_h_align_preserve_strict_ct_tbl_pr_order() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="8000" w:type="dxa"/><w:tblLook w:val="04A0"/></w:tblPr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>Score</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>10</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>20</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );

        let (apa_doc, apa_rep) = table_style_preset(doc, 0, TablePreset::Apa, true, true).unwrap();
        assert_eq!(apa_rep.action, "table_style_apa");
        assert!(apa_doc.contains(r#"<w:top w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#));
        assert!(apa_doc.contains(r#"<w:insideV w:val="none"/>"#));

        let (ieee_doc, ieee_rep) =
            table_style_preset(doc, 0, TablePreset::Ieee, true, true).unwrap();
        assert_eq!(ieee_rep.action, "table_style_ieee");
        assert!(
            ieee_doc.contains(r#"<w:top w:val="double" w:sz="4" w:space="0" w:color="auto"/>"#)
        );
        assert!(
            ieee_doc.contains(r#"<w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#)
        );

        // Transitioning from three-line/ieee to Grid replaces leftover w:val="none" cell borders.
        let (grid_doc, grid_rep) =
            table_style_preset(&ieee_doc, 0, TablePreset::Grid, false, true).unwrap();
        assert_eq!(grid_rep.action, "table_style_grid");
        assert!(
            grid_doc.contains(r#"<w:insideV w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#)
        );
        assert!(!grid_doc.contains(r#"<w:left w:val="none"/>"#));

        // Props: table-level --h-align center + --preset three-line + margins -> strict CT_TblPr order.
        let (tbl_props_doc, _) = table_set_props(
            doc,
            0,
            &TablePropsSpec {
                h_align: Some(TableHAlign::Center),
                preset: Some(TablePreset::ThreeLine),
                cell_margins: Some(CellMarginsSpec {
                    top: Some(60),
                    bottom: Some(60),
                    left: None,
                    right: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let pos = |pat: &str| tbl_props_doc.find(pat).expect(pat);
        assert!(pos("<w:tblW") < pos(r#"<w:jc w:val="center"/>"#));
        assert!(pos(r#"<w:jc w:val="center"/>"#) < pos("<w:tblBorders>"));
        assert!(pos("<w:tblBorders>") < pos("<w:tblCellMar>"));
        assert!(pos("<w:tblCellMar>") < pos("<w:tblLook"));

        // Cell-scoped h_align sets <w:pPr><w:jc w:val="right"/></w:pPr> on targeted cell only.
        let (cell_aligned, _) = table_set_props(
            &tbl_props_doc,
            0,
            &TablePropsSpec {
                rows: Some(vec![1, 2]),
                cols: Some(vec![1]),
                h_align: Some(TableHAlign::Right),
                ..Default::default()
            },
        )
        .unwrap();
        let idx = DocumentIndex::parse(&cell_aligned).unwrap();
        let rows = parse_table_structure(&cell_aligned, idx.tables[0].span).unwrap();
        assert!(
            !rows[0].cells[1]
                .span
                .slice(&cell_aligned)
                .contains(r#"<w:jc w:val="right"/>"#)
        );
        assert!(
            rows[1].cells[1]
                .span
                .slice(&cell_aligned)
                .contains(r#"<w:pPr><w:jc w:val="right"/></w:pPr>"#)
        );
        assert!(
            rows[2].cells[1]
                .span
                .slice(&cell_aligned)
                .contains(r#"<w:pPr><w:jc w:val="right"/></w:pPr>"#)
        );
    }

    #[test]
    fn table_set_formula_evaluates_directions_ranges_gridspan_and_nested_tables() {
        let inner_tbl =
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>999</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let doc = format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>Q1</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>Q2</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>RowSum</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>Alpha</w:t></w:r></w:p>{inner_tbl}<w:p><w:r><w:t></w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>10</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>$20.50</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>Beta</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>1,000</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>30</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>Summary</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"</w:tbl></w:body></w:document>"#
            ),
            inner_tbl = inner_tbl
        );

        // 1. SUM(LEFT) at row 1 col 3 -> 10 + 20.50 = 30.5
        let (d1, r1) = table_set_formula(&doc, 0, 1, 3, "SUM(LEFT)").unwrap();
        assert_eq!(r1.cached_value, "30.5");
        assert_eq!(r1.cells_evaluated, 2);
        assert!(d1.contains(r#"<w:fldChar w:fldCharType="begin"/>"#));
        assert!(d1.contains(" =SUM(LEFT) "));
        assert!(d1.contains(r#"<w:fldChar w:fldCharType="separate"/>"#));
        assert!(d1.contains("<w:t>30.5</w:t>"));
        assert!(d1.contains(r#"<w:fldChar w:fldCharType="end"/>"#));
        // Nested table 999 untouched!
        assert!(d1.contains(inner_tbl));

        // 2. AVERAGE(B2:C3) -> (10 + 20.5 + 1000 + 30) / 4 = 265.125
        let (d2, r2) = table_set_formula(&d1, 0, 3, 1, "=average(b2:c3)").unwrap();
        assert_eq!(r2.expr, "=AVERAGE(B2:C3)");
        assert_eq!(r2.cached_value, "265.125");
        assert_eq!(r2.cells_evaluated, 4);

        // 3. COUNT(ABOVE) at row 3 col 2 -> Q1/Q2 rows 1..2 numeric ("20.50", "30", skips header "Q2") -> 2
        let (d3, r3) = table_set_formula(&d2, 0, 3, 2, "COUNT(ABOVE)").unwrap();
        assert_eq!(r3.cached_value, "2");

        // 4. MIN(RIGHT) / MAX(BELOW)
        let (d4, r4) = table_set_formula(&d3, 0, 1, 0, "MIN(RIGHT)").unwrap();
        // Preserves nested table in cell (1,0) while updating outer paragraph to MIN=10!
        assert!(d4.contains(inner_tbl));
        assert_eq!(r4.cached_value, "10");

        let (_d5, r5) = table_set_formula(&d4, 0, 0, 2, "MAX(BELOW)").unwrap();
        assert_eq!(r5.cached_value, "30");

        // Reject unsupported function and empty AVERAGE
        assert!(table_set_formula(&doc, 0, 3, 1, "MEDIAN(ABOVE)").is_err());
        assert!(table_set_formula(&doc, 0, 0, 1, "AVERAGE(ABOVE)").is_err());
    }

    #[test]
    fn table_export_and_from_csv_roundtrip_handles_rfc4180_cjk_spans_and_nested_tables() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Results Section</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );

        let csv_in = "\u{FEFF}\"Metric, Unit\",\"Quote \"\"Test\"\"\",中文列\r\n\"Line1\nLine2\",42,\"气候模型\"\r\nAlpha,3.14\r\n";
        let (doc_with_tbl, rep_in) = table_from_csv(
            base_doc,
            csv_in,
            &TableFromCsvOptions {
                after: Some("Results Section".to_string()),
                preset: Some(TablePreset::ThreeLine),
                has_header: true,
                delimiter: ',',
            },
        )
        .unwrap();
        assert_eq!(rep_in.table_idx, 0);
        assert_eq!(rep_in.rows, 3);
        assert_eq!(rep_in.cols, 3);
        assert!(doc_with_tbl.contains("<w:tblHeader/>"));
        assert!(doc_with_tbl.contains(r#"<w:top w:val="single" w:sz="12""#));
        assert!(doc_with_tbl.contains(r#"<w:bottom w:val="single" w:sz="6""#));
        assert!(
            doc_with_tbl.find("Results Section").unwrap() < doc_with_tbl.find("<w:tbl>").unwrap()
        );
        assert!(doc_with_tbl.find("</w:tbl>").unwrap() < doc_with_tbl.find("<w:sectPr>").unwrap());

        // Export back as CSV, TSV, MD, JSON and verify exact lossless RFC-4180 roundtrip.
        let exp_csv = table_export(&doc_with_tbl, 0, TableExportFormat::Csv).unwrap();
        assert_eq!(exp_csv.rows, 3);
        assert_eq!(exp_csv.cols, 3);
        assert_eq!(
            exp_csv.matrix[0],
            vec!["Metric, Unit", "Quote \"Test\"", "中文列"]
        );
        assert_eq!(exp_csv.matrix[1], vec!["Line1\nLine2", "42", "气候模型"]);
        assert_eq!(exp_csv.matrix[2], vec!["Alpha", "3.14", ""]);
        assert!(exp_csv.content.contains("\"Metric, Unit\""));
        assert!(exp_csv.content.contains("\"Quote \"\"Test\"\"\""));
        assert!(exp_csv.content.contains("\"Line1\nLine2\""));

        let parsed_back = parse_delimited_csv(&exp_csv.content, ',').unwrap();
        assert_eq!(parsed_back, exp_csv.matrix);

        let exp_tsv = table_export(&doc_with_tbl, 0, TableExportFormat::Tsv).unwrap();
        assert_eq!(
            parse_delimited_csv(&exp_tsv.content, '\t').unwrap(),
            exp_csv.matrix
        );

        let exp_md = table_export(&doc_with_tbl, 0, TableExportFormat::Md).unwrap();
        assert!(
            exp_md
                .content
                .contains("| Metric, Unit | Quote \"Test\" | 中文列 |")
        );
        assert!(exp_md.content.contains("Line1<br>Line2"));

        let exp_json = table_export(&doc_with_tbl, 0, TableExportFormat::Json).unwrap();
        assert!(exp_json.content.starts_with('['));
        assert!(exp_json.content.ends_with(']'));
        assert!(exp_json.content.contains(r#""Metric, Unit""#));
        assert!(exp_json.content.contains(r#""Quote \"Test\"""#));
        assert!(exp_json.content.contains(r#""Line1\nLine2""#));
        assert!(exp_json.content.contains(r#""中文列""#));
        assert_eq!(exp_json.matrix, exp_csv.matrix);

        // Verify gridSpan + vMerge + nested table normalization on export.
        let merged_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Grouped</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Extra</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Band</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>10</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Outer</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>INNER</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>20</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>30</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let merged_exp = table_export(merged_doc, 0, TableExportFormat::Csv).unwrap();
        assert!(merged_exp.has_nested_tables);
        assert_eq!(
            merged_exp.matrix,
            vec![
                vec!["Grouped", "", "Extra"],
                vec!["Band", "10", "Outer"],
                vec!["", "20", "30"],
            ]
        );
        assert_eq!(merged_exp.content, "Grouped,,Extra\nBand,10,Outer\n,20,30");
    }

    #[test]
    fn tracked_row_insert_append_delete_and_accept_reject_roundtrips() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:tbl>"#,
            r#"<w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc><w:tcPr><w:tcW w:w="4000"/></w:tcPr><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>Alpha</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p></w:tc><w:tc><w:p><w:r><w:t>1.0</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl><w:sectPr/></w:body></w:document>"#,
        );
        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-01-01T00:00:00Z".to_string()),
            ..Default::default()
        };

        // 1. Tracked append emits <w:trPr><w:ins .../></w:trPr> in CT_TrPr order.
        let idx0 = DocumentIndex::parse(doc).unwrap();
        let (appended, rep_app) = table_append_row(
            doc,
            &idx0,
            0,
            &["Beta".to_string(), "2.0".to_string()],
            &opts,
        )
        .unwrap();
        assert!(rep_app.track_changes);
        assert!(appended.contains("<w:cantSplit/><w:ins "));
        verify_well_formed_xml(&appended).unwrap();

        // 2. Tracked insert before row 1 emits <w:trPr><w:ins .../></w:trPr>.
        let (inserted, rep_ins) = table_insert_row(
            &appended,
            0,
            1,
            &["Gamma".to_string(), "3.0".to_string()],
            &opts,
        )
        .unwrap();
        assert!(rep_ins.track_changes);
        verify_well_formed_xml(&inserted).unwrap();

        // Rejecting all revisions deletes both newly inserted rows cleanly!
        let idx_ins = DocumentIndex::parse(&inserted).unwrap();
        let revs = crate::accept::list_revisions(&inserted, &idx_ins);
        assert!(
            revs.iter()
                .any(|r| r.kind == "ins" && r.author == "Reviewer")
        );
        let (rejected_ins, _) = crate::accept::reject_revisions(
            &inserted,
            &idx_ins,
            &crate::accept::RevisionFilter::default(),
            true,
        )
        .unwrap();
        let rows_after_reject = parse_table_structure(
            &rejected_ins,
            DocumentIndex::parse(&rejected_ins).unwrap().tables[0].span,
        )
        .unwrap();
        assert_eq!(rows_after_reject.len(), 2);
        assert_eq!(rows_after_reject[1].cells[0].text, "Alpha");

        // Accepting all revisions strips <w:trPr><w:ins/> while keeping <w:cantSplit/> and cell text!
        let (accepted_ins, _) = crate::accept::accept_all_revisions(&inserted, &idx_ins).unwrap();
        assert!(!accepted_ins.contains("<w:ins"));
        assert!(accepted_ins.contains("<w:cantSplit/>"));
        let rows_after_accept = parse_table_structure(
            &accepted_ins,
            DocumentIndex::parse(&accepted_ins).unwrap().tables[0].span,
        )
        .unwrap();
        assert_eq!(rows_after_accept.len(), 4);
        assert_eq!(rows_after_accept[1].cells[0].text, "Gamma");
        assert_eq!(rows_after_accept[3].cells[0].text, "Beta");

        // 3. Tracked delete row 1 on original doc emits <w:trPr><w:del .../></w:trPr> + <w:delText>, keeping <w:pPr>, <w:tcPr>, <m:oMath>.
        let (deleted_tr, rep_del) = table_delete_row_tracked(doc, 0, 1, &opts).unwrap();
        assert!(rep_del.track_changes);
        assert!(deleted_tr.contains("<w:cantSplit/><w:del "));
        assert!(deleted_tr.contains("<w:delText>Alpha</w:delText>"));
        assert!(deleted_tr.contains("<w:delText>1.0</w:delText>"));
        assert!(deleted_tr.contains(r#"<w:tcW w:w="4000"/>"#));
        assert!(deleted_tr.contains(r#"<w:jc w:val="center"/>"#));
        assert!(deleted_tr.contains("<m:oMath>"));
        verify_well_formed_xml(&deleted_tr).unwrap();

        let idx_del = DocumentIndex::parse(&deleted_tr).unwrap();
        // Rejecting restores the row and unwraps <w:delText> back to <w:t>!
        let (restored, _) = crate::accept::reject_revisions(
            &deleted_tr,
            &idx_del,
            &crate::accept::RevisionFilter::default(),
            true,
        )
        .unwrap();
        assert!(!restored.contains("<w:del"));
        assert!(!restored.contains("<w:delText"));
        let rows_restored = parse_table_structure(
            &restored,
            DocumentIndex::parse(&restored).unwrap().tables[0].span,
        )
        .unwrap();
        assert_eq!(rows_restored.len(), 2);
        assert_eq!(rows_restored[1].cells[0].text, "Alpha");
        assert_eq!(rows_restored[1].cells[1].text, "1.0");

        // Accepting removes the entire <w:tr> row!
        let (accepted_del, _) = crate::accept::accept_all_revisions(&deleted_tr, &idx_del).unwrap();
        assert!(!accepted_del.contains("Alpha"));
        assert!(!accepted_del.contains("<w:del"));
        let rows_deleted = parse_table_structure(
            &accepted_del,
            DocumentIndex::parse(&accepted_del).unwrap().tables[0].span,
        )
        .unwrap();
        assert_eq!(rows_deleted.len(), 1);
        assert_eq!(rows_deleted[0].cells[0].text, "Metric");
    }

    #[test]
    fn table_convert_to_text_preserves_ppr_comments_math_citations_and_strips_dummy_paras() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Before</w:t></w:r></w:p>"#,
            r#"<w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:commentRangeStart w:id="0"/><w:ins w:id="1" w:author="Ed"><w:r><w:t>Cell 1</w:t></w:r></w:ins><w:commentRangeEnd w:id="0"/></w:p><w:p/></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Math: </w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>OuterBefore</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>NestedCell</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/></w:tc>"#,
            r#"<w:tc><w:p><w:del w:id="2" w:author="Ed"><w:r><w:delText>Old</w:delText></w:r></w:del><w:r><w:t>Final</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl>"#,
            r#"<w:p><w:r><w:t>After</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (converted, count) = table_convert_to_text(doc, &idx, 0).unwrap();
        assert_eq!(count, 5);
        assert!(!converted.contains("<w:tbl>"));
        assert!(converted.contains(r#"<w:jc w:val="center"/>"#));
        assert!(converted.contains(r#"<w:commentRangeStart w:id="0"/>"#));
        assert!(converted.contains(r#"<w:ins w:id="1""#));
        assert!(converted.contains("<m:oMath>"));
        assert!(converted.contains(r#"<w:del w:id="2""#));
        assert!(converted.contains("NestedCell"));

        let out_idx = DocumentIndex::parse(&converted).unwrap();
        assert_eq!(out_idx.tables.len(), 0);
        let texts: Vec<&str> = out_idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .collect();
        assert_eq!(
            texts,
            vec![
                "Before",
                "Cell 1",
                "Math: ",
                "OuterBefore",
                "NestedCell",
                "Final",
                "After"
            ]
        );
    }

    #[test]
    fn crlf_multiline_table_cell_and_csv_strip_carriage_returns_from_wt() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Old</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, _) = table_set_cell(doc, &idx, 0, 0, 0, "Alpha\r\nBeta\r", &opts).unwrap();
        assert!(!updated.contains('\r'));
        assert!(updated.contains("<w:t>Alpha</w:t>"));
        assert!(updated.contains("<w:t>Beta</w:t>"));

        let csv_opts = TableFromCsvOptions::default();
        let (with_csv, _) =
            table_from_csv(&updated, "H1,H2\r\n\"C1\r\nC2\",D1\r\n", &csv_opts).unwrap();
        assert!(!with_csv.contains('\r'));
        assert!(with_csv.contains("<w:t>C1</w:t>"));
        assert!(with_csv.contains("<w:t>C2</w:t>"));
    }

    #[test]
    fn table_props_fit_text_schema_order_and_idempotency() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/><w:textDirection w:val="lrTb"/><w:vAlign w:val="center"/><w:hideMark/></w:tcPr><w:p><w:r><w:t>指标</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tcPr><w:tcFitText w:val="1"/></w:tcPr><w:p><w:r><w:t>数值</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>备注</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );

        // 1. Set fit_text = Some(true) on col 0 and col 2; verify strict CT_TcPr order:
        //    w:tcW < w:textDirection < w:tcFitText < w:vAlign < w:hideMark.
        let (fitted, rep_set) = table_set_props(
            doc,
            0,
            &TablePropsSpec {
                rows: Some(vec![0]),
                cols: Some(vec![0, 2]),
                fit_text: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_set.replacements, 2);

        let idx_f = DocumentIndex::parse(&fitted).unwrap();
        let rows_f = parse_table_structure(&fitted, idx_f.tables[0].span).unwrap();
        let c0_xml = rows_f[0].cells[0].span.slice(&fitted);
        let pos = |s: &str, pat: &str| s.find(pat).expect(pat);
        assert!(pos(c0_xml, "<w:tcW") < pos(c0_xml, "<w:textDirection"));
        assert!(pos(c0_xml, "<w:textDirection") < pos(c0_xml, "<w:tcFitText/>"));
        assert!(pos(c0_xml, "<w:tcFitText/>") < pos(c0_xml, "<w:vAlign"));
        assert!(pos(c0_xml, "<w:vAlign") < pos(c0_xml, "<w:hideMark/>"));
        // Col 1 untouched (still has w:val="1") and col 2 gained <w:tcPr><w:tcFitText/></w:tcPr>.
        assert!(
            rows_f[0].cells[1]
                .span
                .slice(&fitted)
                .contains(r#"<w:tcFitText w:val="1"/>"#)
        );
        assert!(
            rows_f[0].cells[2]
                .span
                .slice(&fitted)
                .contains("<w:tcPr><w:tcFitText/></w:tcPr>")
        );

        // 2. Idempotent re-apply of fit_text = Some(true) on cols [0, 2] performs 0 edits.
        let (fitted_again, rep_idemp_set) = table_set_props(
            &fitted,
            0,
            &TablePropsSpec {
                rows: Some(vec![0]),
                cols: Some(vec![0, 2]),
                fit_text: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_idemp_set.replacements, 0);
        assert_eq!(fitted_again, fitted);

        // 3. Clear fit_text = Some(false) across all cells:
        //    - col 0 keeps sibling tcPr properties without <w:tcFitText/>
        //    - col 1 (had <w:tcFitText w:val="1"/>) & col 2 drop empty <w:tcPr> completely.
        let (cleared, rep_clear) = table_set_props(
            &fitted,
            0,
            &TablePropsSpec {
                fit_text: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_clear.replacements, 3);
        assert!(!cleared.contains("tcFitText"));
        let idx_c = DocumentIndex::parse(&cleared).unwrap();
        let rows_c = parse_table_structure(&cleared, idx_c.tables[0].span).unwrap();
        let c0_c = rows_c[0].cells[0].span.slice(&cleared);
        assert!(c0_c.contains("<w:textDirection"));
        assert!(c0_c.contains("<w:vAlign"));
        assert!(!rows_c[0].cells[1].span.slice(&cleared).contains("<w:tcPr"));
        assert!(!rows_c[0].cells[2].span.slice(&cleared).contains("<w:tcPr"));

        // 4. Idempotent re-apply of fit_text = Some(false) performs 0 edits.
        let (cleared_again, rep_idemp_clear) = table_set_props(
            &cleared,
            0,
            &TablePropsSpec {
                fit_text: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_idemp_clear.replacements, 0);
        assert_eq!(cleared_again, cleared);
    }

    #[test]
    fn table_math_markup_auto_declares_xmlns_m_and_passes_part_validation() {
        let base = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let opts = EditOptions {
            track_changes: false,
            author: "Tester".into(),
            date_iso: None,
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        let idx = DocumentIndex::parse(base).unwrap();
        let (set_out, _) = table_set_cell(base, &idx, 0, 0, 1, "Rate $x^2$", &opts).unwrap();
        assert!(set_out.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)));
        assert!(set_out.contains("<m:oMath>"));
        wordx_span::verify_well_formed_part_xml(&set_out).unwrap();

        let (append_out, _) = table_append_row(
            base,
            &idx,
            0,
            &["Slope".to_string(), "$x^2$".to_string()],
            &opts,
        )
        .unwrap();
        assert!(append_out.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)));
        assert!(append_out.contains("<m:oMath>"));
        wordx_span::verify_well_formed_part_xml(&append_out).unwrap();

        let (insert_out, _) = table_insert_row(
            base,
            0,
            0,
            &["Prior".to_string(), "$x^2$".to_string()],
            &opts,
        )
        .unwrap();
        assert!(insert_out.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)));
        assert!(insert_out.contains("<m:oMath>"));
        wordx_span::verify_well_formed_part_xml(&insert_out).unwrap();
    }

    #[test]
    fn table_set_col_widths_handles_paired_tbl_w_and_grid_col_elements() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="5000" w:type="dxa"></w:tblW></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="2500"></w:gridCol><w:gridCol w:w="2500"></w:gridCol></w:tblGrid>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="2500" w:type="dxa"></w:tcW></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="2500" w:type="dxa"></w:tcW></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );

        let updated = table_set_col_widths(doc, 0, &[3000, 5000], false, 0).unwrap();
        verify_well_formed_xml(&updated).unwrap();
        wordx_span::verify_well_formed_part_xml(&updated).unwrap();
        assert!(!updated.contains("</w:tblW>"));
        assert!(!updated.contains("</w:gridCol>"));
        assert!(!updated.contains("</w:tcW>"));
        assert!(updated.contains(r#"<w:tblW w:w="8000" w:type="dxa"/>"#));
        assert!(updated.contains(r#"<w:gridCol w:w="3000"/><w:gridCol w:w="5000"/>"#));
        assert!(updated.contains(r#"<w:tcW w:w="3000" w:type="dxa"/>"#));
        assert!(updated.contains(r#"<w:tcW w:w="5000" w:type="dxa"/>"#));

        let idx = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(
            parse_tbl_grid_col_widths(&updated, idx.tables[0].span),
            vec![3000, 5000]
        );
    }

    #[test]
    fn gutter_aware_full_width_csv_col_widths_and_three_line_centering() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Sec 0</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
            r#"<w:p><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tblPr><w:tblW w:w="9298" w:type="dxa"/><w:jc w:val="left"/><w:tblLook w:val="04A0"/></w:tblPr><w:tblGrid><w:gridCol w:w="4649"/><w:gridCol w:w="4649"/></w:tblGrid><w:tr><w:tc><w:tcPr><w:tcW w:w="4649" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4649" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="400"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );

        // 1. Existing table in Sec 1 (16838 - 2880 - 400 = 13558) resized via percentage widths
        //    gets exact 13558 total width and <w:jc w:val="center"/> in strict CT_TblPr order.
        let resized = table_set_col_widths_in_section(doc, 0, &[40, 60], true).unwrap();
        verify_well_formed_xml(&resized).unwrap();
        assert!(resized.contains(r#"<w:tblW w:w="13558" w:type="dxa"/>"#));
        assert!(resized.contains(r#"<w:gridCol w:w="5423"/><w:gridCol w:w="8135"/>"#));
        assert!(resized.contains(r#"<w:jc w:val="center"/>"#));
        let tbl_pr_pos = |s: &str| resized.find(s).unwrap();
        assert!(tbl_pr_pos("<w:tblW") < tbl_pr_pos(r#"<w:jc w:val="center"/>"#));
        assert!(tbl_pr_pos(r#"<w:jc w:val="center"/>"#) < tbl_pr_pos("<w:tblLook"));

        // 2. Three-line preset on left-aligned table without negative tblInd centers it in strict CT_TblPr order.
        let (styled, _) = table_style_three_line(doc, 0).unwrap();
        verify_well_formed_xml(&styled).unwrap();
        assert!(styled.contains(r#"<w:jc w:val="center"/>"#));
        assert!(
            styled.find("<w:tblW").unwrap() < styled.find(r#"<w:jc w:val="center"/>"#).unwrap()
        );
        assert!(
            styled.find(r#"<w:jc w:val="center"/>"#).unwrap()
                < styled.find("<w:tblBorders>").unwrap()
        );
        assert!(styled.find("<w:tblBorders>").unwrap() < styled.find("<w:tblLook").unwrap());

        // 3. Explicit negative tblInd with left alignment is preserved when styling three-line.
        let neg_ind_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl><w:tblPr><w:tblW w:w="9014" w:type="dxa"/><w:jc w:val="left"/><w:tblInd w:w="-108" w:type="dxa"/></w:tblPr><w:tr><w:tc><w:p><w:r><w:t>H</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let (neg_styled, _) = table_style_three_line(neg_ind_doc, 0).unwrap();
        assert!(neg_styled.contains(r#"<w:jc w:val="left"/>"#));
        assert!(neg_styled.contains(r#"<w:tblInd w:w="-108" w:type="dxa"/>"#));

        // 4. table_from_csv in Sec 0 (usable = 9014) creates 3-col centered table totaling 9014 twips.
        let (csv_out, _) = table_from_csv(
            doc,
            "Col1,Col2,Col3\n1,2,3\n",
            &TableFromCsvOptions {
                after: Some("Sec 0".to_string()),
                preset: Some(TablePreset::ThreeLine),
                has_header: true,
                delimiter: ',',
            },
        )
        .unwrap();
        verify_well_formed_xml(&csv_out).unwrap();
        assert!(csv_out.contains(
            r#"<w:tblPr><w:tblW w:w="9014" w:type="dxa"/><w:jc w:val="center"/><w:tblBorders>"#
        ));
        assert!(
            csv_out.contains(
                r#"<w:gridCol w:w="3005"/><w:gridCol w:w="3005"/><w:gridCol w:w="3004"/>"#
            )
        );
    }

    #[test]
    fn nested_ins_finalize_split_and_replace_text_track_preserves_wrappers() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:ins w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z">"#,
            r#"<w:r><w:t xml:space="preserve">Outer1 </w:t></w:r>"#,
            r#"<w:ins w:id="2" w:author="Bob" w:date="2026-12-02T00:00:00Z">"#,
            r#"<w:r><w:t>Inner target</w:t></w:r>"#,
            r#"</w:ins>"#,
            r#"<w:r><w:t xml:space="preserve"> Outer2</w:t></w:r>"#,
            r#"</w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let clusters = wordx_span::extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(clusters.len(), 3);

        // Verify finalize_split_ins_patch collapses boundary splits cleanly for both outer & inner.
        let outer_ins = clusters[0].ins_wrapper.as_ref().unwrap();
        let mut outer_patch_xml =
            r#"</w:ins><w:del w:id="9"><w:r><w:delText>Outer1</w:delText></w:r></w:del>"#
                .to_string();
        let outer_span = crate::track::finalize_split_ins_patch(
            Some(outer_ins),
            clusters[0].runs[0].run_span.start,
            clusters[0].runs[0].run_span.end,
            &mut outer_patch_xml,
            None,
        );
        assert_eq!(outer_span.start, outer_ins.ins_span.start);
        assert!(!outer_patch_xml.starts_with("</w:ins>"));

        let inner_ins = clusters[1].ins_wrapper.as_ref().unwrap();
        let reopen_inner = crate::track::reopen_ins_tag_with_id(&inner_ins.open_tag, 99);
        let mut inner_patch_xml = format!(
            r#"</w:ins><w:del w:id="9"><w:r><w:delText>Inner target</w:delText></w:r></w:del>{reopen_inner}"#
        );
        let inner_span = crate::track::finalize_split_ins_patch(
            Some(inner_ins),
            clusters[1].runs[0].run_span.start,
            clusters[1].runs[0].run_span.end,
            &mut inner_patch_xml,
            Some(&reopen_inner),
        );
        assert_eq!(inner_span, inner_ins.ins_span);
        assert!(!inner_patch_xml.starts_with("</w:ins>"));
        assert!(!inner_patch_xml.ends_with(&reopen_inner));

        // Verify replace-text --track on outer lead, inner, and outer tail keeps valid XML and IDs.
        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-03T00:00:00Z".to_string()),
            mode: crate::RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        let (u_outer1, _) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Outer1",
            "First",
            false,
            &opts,
        )
        .unwrap();
        let idx1 = crate::track::assert_clean_ins_xml(&u_outer1, "nested_ins_outer1");
        assert_eq!(idx1.paragraphs[0].final_text, "First Inner target Outer2");
        assert!(u_outer1.contains(r#"w:author="Alice""#));
        assert!(u_outer1.contains(r#"w:author="Bob""#));

        let (u_inner, _) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Inner",
            "Nested",
            false,
            &opts,
        )
        .unwrap();
        let idx2 = crate::track::assert_clean_ins_xml(&u_inner, "nested_ins_inner");
        assert_eq!(idx2.paragraphs[0].final_text, "Outer1 Nested target Outer2");
        assert!(u_inner.contains(r#"w:author="Alice""#));
        assert!(u_inner.contains(r#"w:author="Bob""#));

        let (u_outer2, _) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Outer2",
            "Last",
            false,
            &opts,
        )
        .unwrap();
        let idx3 = crate::track::assert_clean_ins_xml(&u_outer2, "nested_ins_outer2");
        assert_eq!(idx3.paragraphs[0].final_text, "Outer1 Inner target Last");
        assert!(u_outer2.contains(r#"w:author="Alice""#));
        assert!(u_outer2.contains(r#"w:author="Bob""#));
    }

    #[test]
    fn table_style_preset_and_set_props_preserve_pr_change_snapshots_and_ignore_mc_fallback() {
        let tbl_pr_change = concat!(
            r#"<w:tblPrChange w:id="10" w:author="OldEd" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/></w:tblBorders></w:tblPr>"#,
            r#"</w:tblPrChange>"#,
        );
        let tr_pr_change = concat!(
            r#"<w:trPrChange w:id="11" w:author="OldEd" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:trPr><w:tblHeader/><w:cantSplit/></w:trPr>"#,
            r#"</w:trPrChange>"#,
        );
        let tc0_pr_change = concat!(
            r#"<w:tcPrChange w:id="12" w:author="OldEd" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:tcPr><w:tcBorders><w:top w:val="single" w:sz="24" w:space="0" w:color="FF0000"/></w:tcBorders><w:shd w:val="clear" w:color="auto" w:fill="FF0000"/></w:tcPr>"#,
            r#"</w:tcPrChange>"#,
        );
        let tc1_pr_change = concat!(
            r#"<w:tcPrChange w:id="13" w:author="OldEd" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:tcPr/>"#,
            r#"</w:tcPrChange>"#,
        );
        let mc_fallback = concat!(
            r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>Hdr</w:t></w:r></mc:Choice>"#,
            r#"<mc:Fallback><w:tbl><w:tblPr><w:tblW w:w="999" w:type="dxa"/></w:tblPr><w:tr><w:trPr/><w:tc><w:tcPr><w:tcBorders><w:top w:val="single"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Fb</w:t></w:r></w:p></w:tc></w:tr></w:tbl></mc:Fallback></mc:AlternateContent>"#,
        );

        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:tbl>"#,
                r#"<w:tblPr><w:tblW w:w="8000" w:type="dxa"/>{tbl_pr_change}</w:tblPr>"#,
                r#"<w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
                r#"<w:tr><w:trPr><w:trHeight w:val="360"/>{tr_pr_change}</w:trPr>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/>{tc0_pr_change}<w:vAlign w:val="center"/></w:tcPr><w:p>{mc_fallback}</w:p></w:tc>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/><w:tcBorders><w:top w:val="single" w:sz="4"/></w:tcBorders>{tc1_pr_change}</w:tcPr><w:p><w:r><w:t>Val</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>R1C0</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>R1C1</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"</w:tbl></w:body></w:document>"#,
            ),
            tbl_pr_change = tbl_pr_change,
            tr_pr_change = tr_pr_change,
            tc0_pr_change = tc0_pr_change,
            tc1_pr_change = tc1_pr_change,
            mc_fallback = mc_fallback,
        );

        // 1. table_style_preset preserves all *PrChange snapshots and ignores mc:Fallback.
        let (styled, _) = table_style_preset(&doc, 0, TablePreset::ThreeLine, true, true).unwrap();
        verify_well_formed_xml(&styled).unwrap();
        wordx_span::verify_well_formed_part_xml(&styled).unwrap();
        assert!(styled.contains(tbl_pr_change));
        assert!(styled.contains(tr_pr_change));
        assert!(styled.contains(tc0_pr_change));
        assert!(styled.contains(tc1_pr_change));
        assert!(styled.contains(mc_fallback));
        // Live <w:tblBorders> / <w:tblHeader/> / <w:cantSplit/> / <w:tcBorders> sit before *PrChange.
        assert!(
            styled
                .find("<w:tblBorders><w:top w:val=\"single\" w:sz=\"12\"")
                .unwrap()
                < styled.find("<w:tblPrChange").unwrap()
        );
        assert!(styled.find("<w:cantSplit/>").unwrap() < styled.find("<w:trPrChange").unwrap());
        assert!(styled.find("<w:tblHeader/>").unwrap() < styled.find("<w:trPrChange").unwrap());
        // Cell 0's newly inserted <w:tcBorders> appears right before <w:tcPrChange>, not inside it.
        let c0_tc_pr_change_pos = styled.find(tc0_pr_change).unwrap();
        let c0_tc_borders_pos = styled
            .find(r#"<w:tcBorders><w:top w:val="single" w:sz="12""#)
            .unwrap();
        assert!(c0_tc_borders_pos < c0_tc_pr_change_pos);

        // 2. table_set_props preserves all *PrChange snapshots (including self-closing <w:tblPr/> in tblPrChange).
        let (set_out, _) = table_set_props(
            &doc,
            0,
            &TablePropsSpec {
                rows: Some(vec![0]),
                tbl_header: Some(true),
                cant_split: Some(true),
                preset: Some(TablePreset::Apa),
                cell_margins: Some(CellMarginsSpec {
                    top: Some(80),
                    bottom: Some(80),
                    left: None,
                    right: None,
                }),
                shading: Some(Some("EEEEEE".to_string())),
                v_align: Some(CellVAlign::Bottom),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&set_out).unwrap();
        wordx_span::verify_well_formed_part_xml(&set_out).unwrap();
        assert!(set_out.contains(tbl_pr_change));
        assert!(set_out.contains(tr_pr_change));
        assert!(set_out.contains(tc0_pr_change));
        assert!(set_out.contains(tc1_pr_change));
        assert!(set_out.contains(mc_fallback));
        assert!(set_out.contains(r#"w:fill="EEEEEE""#));
        assert!(set_out.contains(r#"<w:vAlign w:val="bottom"/>"#));

        // 3. Self-closing <w:tblPr/> inside <w:tblPrChange> + table_set_col_widths also stay intact.
        let empty_snap_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="6000" w:type="dxa"/><w:tblPrChange w:id="20" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:tblPr/></w:tblPrChange></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>"#,
            r#"<w:tr><w:trPr><w:trPrChange w:id="21" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:trPr/></w:trPrChange></w:trPr>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let (empty_preset_out, _) =
            table_style_preset(empty_snap_doc, 0, TablePreset::Grid, true, true).unwrap();
        verify_well_formed_xml(&empty_preset_out).unwrap();
        assert!(empty_preset_out.contains(r#"<w:tblPrChange w:id="20" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:tblPr/></w:tblPrChange>"#));
        assert!(empty_preset_out.contains(r#"<w:trPrChange w:id="21" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:trPr/></w:trPrChange>"#));

        let (empty_props_out, _) = table_set_props(
            empty_snap_doc,
            0,
            &TablePropsSpec {
                h_align: Some(TableHAlign::Center),
                cant_split: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        verify_well_formed_xml(&empty_props_out).unwrap();
        assert!(empty_props_out.contains(r#"<w:tblPrChange w:id="20" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:tblPr/></w:tblPrChange>"#));
        assert!(empty_props_out.contains(r#"<w:trPrChange w:id="21" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:trPr/></w:trPrChange>"#));

        let widths_out = table_set_col_widths(empty_snap_doc, 0, &[2500, 3500], false, 0).unwrap();
        verify_well_formed_xml(&widths_out).unwrap();
        assert!(widths_out.contains(r#"<w:tblPrChange w:id="20" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:tblPr/></w:tblPrChange>"#));
    }

    #[test]
    fn table_set_cell_and_formula_preserve_nested_and_trailing_while_merge_clears_duplication() {
        let inner_one =
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>100</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let inner_two =
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>200</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
                r#"<w:tr><w:tc><w:p><w:r><w:t>10</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>20</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"<w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>LeadOld</w:t></w:r></w:p>{inner_one}<w:p><w:r><w:t>InterOld</w:t></w:r></w:p>{inner_two}<w:p><w:r><w:t>TrailOld</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>30</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr>"#,
                r#"</w:tbl><w:sectPr/></w:body></w:document>"#,
            ),
            inner_one = inner_one,
            inner_two = inner_two
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (set_out, _) =
            table_set_cell(&doc, &idx, 0, 1, 0, "BrandNew", &EditOptions::default()).unwrap();
        verify_well_formed_xml(&set_out).unwrap();
        wordx_span::verify_well_formed_part_xml(&set_out).unwrap();
        assert!(set_out.contains("BrandNew"));
        assert!(!set_out.contains("LeadOld"));
        assert!(set_out.contains("TrailOld"));
        assert!(set_out.contains(inner_one));
        assert!(set_out.contains(inner_two));

        let (formula_out, rep) = table_set_formula(&doc, 0, 1, 0, "=SUM(ABOVE)").unwrap();
        verify_well_formed_xml(&formula_out).unwrap();
        wordx_span::verify_well_formed_part_xml(&formula_out).unwrap();
        assert_eq!(rep.cached_value, "10");
        assert!(!formula_out.contains("LeadOld"));
        assert!(formula_out.contains("TrailOld"));
        assert!(formula_out.contains(inner_one));
        assert!(formula_out.contains(inner_two));

        let merged_out = table_merge_cells(&doc, 0, 1, 0, 1, 1).unwrap();
        verify_well_formed_xml(&merged_out).unwrap();
        wordx_span::verify_well_formed_part_xml(&merged_out).unwrap();
        assert_eq!(merged_out.matches("InterOld").count(), 1);
        assert_eq!(merged_out.matches("TrailOld").count(), 1);
        assert!(merged_out.contains("30"));
        assert!(merged_out.contains(inner_one));
        assert!(merged_out.contains(inner_two));
        assert!(merged_out.contains(&format!("{inner_two}<w:p/></w:tc>")));
    }

    #[test]
    fn table_merge_cells_preserves_absorbed_text_avoids_trailing_duplication_and_keeps_nontext_ooxml()
     {
        let wrap_tbl = |body: &str| {
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:body>{body}<w:sectPr/></w:body></w:document>"#
            )
        };

        let doc_drop = wrap_tbl(
            r#"<w:tbl><w:tr><w:tc><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/></w:tc><w:tc><w:p><w:r><w:t>AbsorbedRight</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        );
        let merged_drop = table_merge_cells(&doc_drop, 0, 0, 0, 0, 1).unwrap();
        wordx_span::verify_well_formed_part_xml(&merged_drop).unwrap();
        assert!(merged_drop.contains("AbsorbedRight"));
        assert!(merged_drop.contains(
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"
        ));

        let doc_dup = wrap_tbl(
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Before</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>After</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Right</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        );
        let merged_dup = table_merge_cells(&doc_dup, 0, 0, 0, 0, 1).unwrap();
        wordx_span::verify_well_formed_part_xml(&merged_dup).unwrap();
        assert_eq!(merged_dup.matches("After").count(), 1);
        assert!(merged_dup.contains("Right"));
        assert!(merged_dup.contains("</w:tbl><w:p/></w:tc>"));

        let doc_math = wrap_tbl(
            r#"<w:tbl><w:tr><w:tc><w:p><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p></w:tc><w:tc><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        );
        let merged_math = table_merge_cells(&doc_math, 0, 0, 0, 0, 1).unwrap();
        wordx_span::verify_well_formed_part_xml(&merged_math).unwrap();
        assert!(merged_math.contains("<m:oMath>"));
        assert!(merged_math.contains("Note"));

        let doc_drawing_nested = wrap_tbl(
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:drawing><wp:inline/></w:drawing></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/></w:tc><w:tc><w:p><w:r><w:t>Caption</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        );
        let merged_drawing = table_merge_cells(&doc_drawing_nested, 0, 0, 0, 0, 1).unwrap();
        wordx_span::verify_well_formed_part_xml(&merged_drawing).unwrap();
        assert!(merged_drawing.contains("<w:drawing><wp:inline/></w:drawing>"));
        assert!(merged_drawing.contains("Caption"));

        let doc_nested_lead_absorbed_math = wrap_tbl(
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Before</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>After</w:t></w:r></w:p></w:tc><w:tc><w:p><m:oMath><m:r><m:t>y</m:t></m:r></m:oMath></w:p></w:tc></w:tr></w:tbl>"#,
        );
        let merged_nested_math =
            table_merge_cells(&doc_nested_lead_absorbed_math, 0, 0, 0, 0, 1).unwrap();
        wordx_span::verify_well_formed_part_xml(&merged_nested_math).unwrap();
        assert_eq!(merged_nested_math.matches("<w:tbl>").count(), 2);
        assert_eq!(merged_nested_math.matches("Inner").count(), 1);
        assert!(merged_nested_math.contains("Before"));
        assert!(merged_nested_math.contains("After"));
        assert!(merged_nested_math.contains("<m:oMath>"));
        assert!(merged_nested_math.contains("</w:tbl><w:p/></w:tc>"));
    }
}
