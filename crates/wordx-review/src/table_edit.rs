use quick_xml::Reader;
use quick_xml::events::Event;
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, TableCellSpan, TableRowSpan, extract_para_style_template,
    inject_ppr_revision_marker, parse_table_structure,
};

use crate::edit::{EditOptions, EditReport, ParaSelector, edit_replace_text};
use crate::rich::compile_inline_xml;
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
    for line in text.split('\n') {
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

fn build_cloned_row_xml(
    doc_xml: &str,
    template_row: &TableRowSpan,
    cells: &[String],
    opts: &EditOptions,
    max_rev_id: u64,
) -> Result<String, ReviewError> {
    let mut row_xml = template_row.span.slice(doc_xml).to_string();
    let row_base = template_row.span.start;
    let date_iso = opts.resolved_date();
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(&opts.author, &date_iso, max_rev_id))
    } else {
        None
    };

    let mut row_patches = PatchSet::new();
    for (cell, val) in template_row.cells.iter().zip(cells.iter()) {
        let rebuilt_paras =
            build_cell_paragraphs_xml(doc_xml, cell, val, opts, &date_iso, tb.as_mut())?;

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
        } else {
            let tc_open_end = cell.span.start
                + cell
                    .span
                    .slice(doc_xml)
                    .find('>')
                    .map(|i| i + 1)
                    .unwrap_or(6);
            row_patches.insert_at(tc_open_end - row_base, rebuilt_paras);
        }
    }

    row_xml = row_patches.apply(&row_xml)?;
    Ok(row_xml)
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
        Some(TrackChangeBuilder::new(
            &opts.author,
            &date_iso,
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    let rebuilt_paras =
        build_cell_paragraphs_xml(doc_xml, cell, text, opts, &date_iso, tb.as_mut())?;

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

    let row_xml =
        build_cloned_row_xml(doc_xml, last_row, cells, opts, index.revision_stats.max_id)?;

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
    } else {
        let last = rows.last().unwrap();
        (last, last.span.end)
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
    let updated = patches.apply(doc_xml)?;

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
pub fn table_delete_row(
    doc_xml: &str,
    table_idx: usize,
    row_idx: usize,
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

    let mut patches = PatchSet::new();
    patches.delete(row.span);
    let updated = patches.apply(doc_xml)?;

    Ok((
        updated,
        EditReport {
            action: "table_delete_row".to_string(),
            para_idx: table_idx,
            replacements: 1,
            track_changes: false,
        },
    ))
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

fn is_post_tbl_borders_child(name: &[u8]) -> bool {
    matches!(
        name,
        b"w:shd"
            | b"w:tblLayout"
            | b"w:tblCellMar"
            | b"w:tblLook"
            | b"w:tblCaption"
            | b"w:tblDescription"
            | b"w:tblPrChange"
    )
}

fn is_post_tc_borders_child(name: &[u8]) -> bool {
    matches!(
        name,
        b"w:shd"
            | b"w:noWrap"
            | b"w:tcMar"
            | b"w:textDirection"
            | b"w:tcFitText"
            | b"w:vAlign"
            | b"w:hideMark"
            | b"w:headers"
            | b"w:cellIns"
            | b"w:cellDel"
            | b"w:cellMerge"
            | b"w:tcPrChange"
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
                patches.replace(
                    pr.full_span,
                    format!("{prefix}>{borders_xml}</{tag_name}>"),
                );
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

/// Applies an academic three-line table style to `table_idx`:
/// - Top border: 1.5pt (`sz="12"`)
/// - Header row bottom border: 0.75pt (`sz="6"`)
/// - Bottom border: 1.5pt (`sz="12"`)
/// - Vertical, left/right, and interior horizontal borders: `val="none"`
/// Preserves existing table/cell widths, spans, and all cell contents via `PatchSet`.
pub fn table_style_three_line(
    doc_xml: &str,
    table_idx: usize,
) -> Result<(String, EditReport), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let tbl = index.tables.get(table_idx).ok_or_else(|| {
        ReviewError::Edit(format!(
            "table index {table_idx} out of range (0..{})",
            index.tables.len()
        ))
    })?;
    let rows = parse_table_structure(doc_xml, tbl.span)?;
    let total_rows = rows.len();

    let base = tbl.span.start;
    let tbl_xml = tbl.span.slice(doc_xml);
    let mut reader = Reader::from_str(tbl_xml);
    reader.config_mut().trim_text(false);

    let mut tbl_depth = 0usize;
    let mut tbl_open_end: Option<usize> = None;
    let mut tbl_pr: Option<PrContainerSpan> = None;
    let mut in_tbl_pr = false;
    let mut in_tbl_borders = false;
    let mut tbl_borders_start = 0usize;

    let mut cur_row_idx: Option<usize> = None;
    let mut next_row_idx = 0usize;
    let mut cur_cell: Option<CellBorderSlot> = None;
    let mut in_tc_pr = false;
    let mut in_tc_borders = false;
    let mut tc_borders_start = 0usize;
    let mut cell_slots: Vec<CellBorderSlot> = Vec::new();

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
                if qn.as_ref() == b"w:tbl" {
                    tbl_depth += 1;
                    if tbl_depth == 1 && tbl_open_end.is_none() {
                        tbl_open_end = Some(base + ev_end);
                    }
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:tblPr" if tbl_pr.is_none() && cur_row_idx.is_none() => {
                        in_tbl_pr = true;
                        tbl_pr = Some(PrContainerSpan::new(
                            ByteSpan {
                                start: base + ev_start,
                                end: base + ev_end,
                            },
                            false,
                        ));
                    }
                    b"w:tblBorders" if in_tbl_pr => {
                        in_tbl_borders = true;
                        tbl_borders_start = base + ev_start;
                    }
                    _ if in_tbl_pr && !in_tbl_borders => {
                        if let Some(ref mut pr) = tbl_pr {
                            if pr.insert_before_child.is_none()
                                && is_post_tbl_borders_child(qn.as_ref())
                            {
                                pr.insert_before_child = Some(base + ev_start);
                            }
                        }
                    }
                    b"w:tr" => {
                        cur_row_idx = Some(next_row_idx);
                        next_row_idx += 1;
                    }
                    b"w:tc" if cur_row_idx.is_some() => {
                        cur_cell = Some(CellBorderSlot {
                            row_idx: cur_row_idx.unwrap(),
                            tc_open_end: base + ev_end,
                            tc_pr: None,
                        });
                    }
                    b"w:tcPr" if cur_cell.is_some() => {
                        if let Some(ref mut cell) = cur_cell {
                            if cell.tc_pr.is_none() {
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
                    }
                    b"w:tcBorders" if in_tc_pr => {
                        in_tc_borders = true;
                        tc_borders_start = base + ev_start;
                    }
                    _ if in_tc_pr && !in_tc_borders => {
                        if let Some(ref mut cell) = cur_cell {
                            if let Some(ref mut pr) = cell.tc_pr {
                                if pr.insert_before_child.is_none()
                                    && is_post_tc_borders_child(qn.as_ref())
                                {
                                    pr.insert_before_child = Some(base + ev_start);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if tbl_depth != 1 {
                    continue;
                }
                let qn = e.name();
                match qn.as_ref() {
                    b"w:tblPr" if tbl_pr.is_none() && cur_row_idx.is_none() => {
                        tbl_pr = Some(PrContainerSpan::new(
                            ByteSpan {
                                start: base + ev_start,
                                end: base + ev_end,
                            },
                            true,
                        ));
                    }
                    b"w:tblBorders" if in_tbl_pr => {
                        if let Some(ref mut pr) = tbl_pr {
                            pr.existing_borders = Some(ByteSpan {
                                start: base + ev_start,
                                end: base + ev_end,
                            });
                        }
                    }
                    _ if in_tbl_pr && !in_tbl_borders => {
                        if let Some(ref mut pr) = tbl_pr {
                            if pr.insert_before_child.is_none()
                                && is_post_tbl_borders_child(qn.as_ref())
                            {
                                pr.insert_before_child = Some(base + ev_start);
                            }
                        }
                    }
                    b"w:tcPr" if cur_cell.is_some() => {
                        if let Some(ref mut cell) = cur_cell {
                            if cell.tc_pr.is_none() {
                                cell.tc_pr = Some(PrContainerSpan::new(
                                    ByteSpan {
                                        start: base + ev_start,
                                        end: base + ev_end,
                                    },
                                    true,
                                ));
                            }
                        }
                    }
                    b"w:tcBorders" if in_tc_pr => {
                        if let Some(ref mut cell) = cur_cell {
                            if let Some(ref mut pr) = cell.tc_pr {
                                pr.existing_borders = Some(ByteSpan {
                                    start: base + ev_start,
                                    end: base + ev_end,
                                });
                            }
                        }
                    }
                    _ if in_tc_pr && !in_tc_borders => {
                        if let Some(ref mut cell) = cur_cell {
                            if let Some(ref mut pr) = cell.tc_pr {
                                if pr.insert_before_child.is_none()
                                    && is_post_tc_borders_child(qn.as_ref())
                                {
                                    pr.insert_before_child = Some(base + ev_start);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:tbl" {
                    tbl_depth = tbl_depth.saturating_sub(1);
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:tblBorders" if in_tbl_borders => {
                        in_tbl_borders = false;
                        if let Some(ref mut pr) = tbl_pr {
                            pr.existing_borders = Some(ByteSpan {
                                start: tbl_borders_start,
                                end: base + ev_end,
                            });
                        }
                    }
                    b"w:tblPr" if in_tbl_pr => {
                        in_tbl_pr = false;
                        if let Some(ref mut pr) = tbl_pr {
                            pr.close_start = Some(base + ev_start);
                            pr.full_span.end = base + ev_end;
                        }
                    }
                    b"w:tcBorders" if in_tc_borders => {
                        in_tc_borders = false;
                        if let Some(ref mut cell) = cur_cell {
                            if let Some(ref mut pr) = cell.tc_pr {
                                pr.existing_borders = Some(ByteSpan {
                                    start: tc_borders_start,
                                    end: base + ev_end,
                                });
                            }
                        }
                    }
                    b"w:tcPr" if in_tc_pr => {
                        in_tc_pr = false;
                        if let Some(ref mut cell) = cur_cell {
                            if let Some(ref mut pr) = cell.tc_pr {
                                pr.close_start = Some(base + ev_start);
                                pr.full_span.end = base + ev_end;
                            }
                        }
                    }
                    b"w:tc" => {
                        in_tc_pr = false;
                        in_tc_borders = false;
                        if let Some(cell) = cur_cell.take() {
                            cell_slots.push(cell);
                        }
                    }
                    b"w:tr" => {
                        cur_row_idx = None;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let tbl_insert_offset = tbl_open_end.ok_or_else(|| {
        ReviewError::Edit(format!("failed to locate <w:tbl> opening tag for table {table_idx}"))
    })?;

    let mut patches = PatchSet::new();
    patch_borders_container(
        doc_xml,
        &mut patches,
        tbl_pr.as_ref(),
        tbl_insert_offset,
        "w:tblPr",
        THREE_LINE_TBL_BORDERS,
    );
    let mut updated_count = 1usize;

    for slot in &cell_slots {
        let is_first = slot.row_idx == 0;
        let is_last = total_rows > 1 && slot.row_idx + 1 == total_rows;
        let borders_xml = if is_first && total_rows == 1 {
            concat!(
                "<w:tcBorders>",
                r#"<w:top w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
                r#"<w:left w:val="none"/>"#,
                r#"<w:bottom w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
                r#"<w:right w:val="none"/>"#,
                "</w:tcBorders>",
            )
        } else if is_first {
            concat!(
                "<w:tcBorders>",
                r#"<w:top w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
                r#"<w:left w:val="none"/>"#,
                r#"<w:bottom w:val="single" w:sz="6" w:space="0" w:color="auto"/>"#,
                r#"<w:right w:val="none"/>"#,
                "</w:tcBorders>",
            )
        } else if is_last {
            if slot.row_idx == 1 {
                concat!(
                    "<w:tcBorders>",
                    r#"<w:left w:val="none"/>"#,
                    r#"<w:bottom w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
                    r#"<w:right w:val="none"/>"#,
                    "</w:tcBorders>",
                )
            } else {
                concat!(
                    "<w:tcBorders>",
                    r#"<w:top w:val="none"/>"#,
                    r#"<w:left w:val="none"/>"#,
                    r#"<w:bottom w:val="single" w:sz="12" w:space="0" w:color="auto"/>"#,
                    r#"<w:right w:val="none"/>"#,
                    "</w:tcBorders>",
                )
            }
        } else if slot
            .tc_pr
            .as_ref()
            .and_then(|pr| pr.existing_borders)
            .is_some()
        {
            if slot.row_idx == 1 {
                concat!(
                    "<w:tcBorders>",
                    r#"<w:left w:val="none"/>"#,
                    r#"<w:bottom w:val="none"/>"#,
                    r#"<w:right w:val="none"/>"#,
                    "</w:tcBorders>",
                )
            } else {
                concat!(
                    "<w:tcBorders>",
                    r#"<w:top w:val="none"/>"#,
                    r#"<w:left w:val="none"/>"#,
                    r#"<w:bottom w:val="none"/>"#,
                    r#"<w:right w:val="none"/>"#,
                    "</w:tcBorders>",
                )
            }
        } else {
            continue;
        };

        patch_borders_container(
            doc_xml,
            &mut patches,
            slot.tc_pr.as_ref(),
            slot.tc_open_end,
            "w:tcPr",
            borders_xml,
        );
        updated_count += 1;
    }

    let updated = patches.apply(doc_xml)?;
    Ok((
        updated,
        EditReport {
            action: "table_style_three_line".to_string(),
            para_idx: table_idx,
            replacements: updated_count,
            track_changes: false,
        },
    ))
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
    if let Some((updated, rep)) = try_toggle_w14_checkbox(doc_xml, index, label, checked, opts)? {
        return Ok((updated, rep));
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

struct SdtCheckboxMatch {
    para_idx: usize,
    checked_span: ByteSpan,
    content_text_span: Option<ByteSpan>,
}

fn try_toggle_w14_checkbox(
    doc_xml: &str,
    index: &DocumentIndex,
    label: &str,
    checked: bool,
    opts: &EditOptions,
) -> Result<Option<(String, EditReport)>, ReviewError> {
    let mut matches: Vec<SdtCheckboxMatch> = Vec::new();

    for (p_idx, para) in index.paragraphs.iter().enumerate() {
        let p_xml = para.span.slice(doc_xml);
        if !p_xml.contains("checkbox") {
            continue;
        }
        let mut reader = Reader::from_str(p_xml);
        reader.config_mut().trim_text(false);

        let mut in_sdt = false;
        let mut sdt_depth = 0usize;
        let mut in_sdt_content = false;
        let mut has_checkbox = false;
        let mut alias_or_tag_matches = false;
        let mut checked_span: Option<ByteSpan> = None;
        let mut content_t_span: Option<ByteSpan> = None;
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
                Event::Start(ref e) | Event::Empty(ref e) => {
                    let is_start = matches!(ev, Event::Start(_));
                    match e.name().as_ref() {
                        b"w:sdt" => {
                            if is_start {
                                if sdt_depth == 0 {
                                    in_sdt = true;
                                    has_checkbox = false;
                                    alias_or_tag_matches = false;
                                    checked_span = None;
                                    content_t_span = None;
                                }
                                sdt_depth += 1;
                            }
                        }
                        b"w:sdtContent" if in_sdt && is_start => {
                            in_sdt_content = true;
                        }
                        b"w14:checkbox" if in_sdt => {
                            has_checkbox = true;
                        }
                        b"w14:checked" if in_sdt => {
                            checked_span = Some(ByteSpan {
                                start: para.span.start + ev_start,
                                end: para.span.start + ev_end,
                            });
                        }
                        b"w:alias" | b"w:tag" if in_sdt => {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w:val" {
                                    let val = String::from_utf8_lossy(&attr.value);
                                    if val.contains(label) {
                                        alias_or_tag_matches = true;
                                    }
                                }
                            }
                        }
                        b"w:t" if in_sdt_content && is_start => {
                            in_t = true;
                            t_text_start = ev_end;
                        }
                        _ => {}
                    }
                }
                Event::End(ref e) => match e.name().as_ref() {
                    b"w:t" if in_t => {
                        in_t = false;
                        if content_t_span.is_none() {
                            content_t_span = Some(ByteSpan {
                                start: para.span.start + t_text_start,
                                end: para.span.start + ev_start,
                            });
                        }
                    }
                    b"w:sdtContent" if in_sdt => {
                        in_sdt_content = false;
                    }
                    b"w:sdt" if sdt_depth > 0 => {
                        sdt_depth -= 1;
                        if sdt_depth == 0 {
                            if has_checkbox
                                && (alias_or_tag_matches || para.final_text.contains(label))
                            {
                                if let Some(cs) = checked_span.take() {
                                    matches.push(SdtCheckboxMatch {
                                        para_idx: p_idx,
                                        checked_span: cs,
                                        content_text_span: content_t_span.take(),
                                    });
                                }
                            }
                            in_sdt = false;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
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
    let mut patches = PatchSet::new();
    let new_val = if checked { "1" } else { "0" };
    let new_glyph = if checked { "\u{2612}" } else { "\u{2610}" };

    let orig_checked = m.checked_span.slice(doc_xml);
    let close = if orig_checked.trim_end().ends_with("/>") {
        "/>"
    } else {
        ">"
    };
    patches.replace(
        m.checked_span,
        format!(r#"<w14:checked w14:val="{new_val}"{close}"#),
    );
    if let Some(t_span) = m.content_text_span {
        patches.replace(t_span, new_glyph);
    }

    let updated = patches.apply(doc_xml)?;
    Ok(Some((
        updated,
        EditReport {
            action: "w14_checkbox".to_string(),
            para_idx: m.para_idx,
            replacements: 1,
            track_changes: opts.track_changes,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RichMode;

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
}
