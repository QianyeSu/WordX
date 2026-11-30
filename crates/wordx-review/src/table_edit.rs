use quick_xml::Reader;
use quick_xml::events::Event;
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
}
