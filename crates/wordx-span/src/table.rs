use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::{ByteSpan, SpanError};

/// Metadata for a single `<w:tr>` table row with absolute byte offsets into `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableRowSpan {
    pub row_idx: usize,
    pub span: ByteSpan,
    pub cells: Vec<TableCellSpan>,
}

fn default_grid_span() -> usize {
    1
}

/// Metadata for a single `<w:tc>` table cell with absolute byte offsets into `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableCellSpan {
    pub row_idx: usize,
    pub col_idx: usize,
    /// Zero-based logical grid column index accounting for preceding `<w:gridSpan>` widths.
    #[serde(default)]
    pub grid_col: usize,
    #[serde(default = "default_grid_span")]
    pub grid_span: usize,
    #[serde(default)]
    pub v_merge: Option<String>,
    #[serde(default)]
    pub has_nested_table: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested_table_spans: Vec<ByteSpan>,
    pub span: ByteSpan,
    pub tc_pr_end: Option<usize>,
    pub paragraph_spans: Vec<ByteSpan>,
    pub text: String,
}

fn read_w_val(
    e: &quick_xml::events::BytesStart<'_>,
    offset: usize,
) -> Result<Option<String>, SpanError> {
    for attr_res in e.attributes() {
        let attr = attr_res.map_err(|err| SpanError::XmlParse {
            offset,
            detail: err.to_string(),
        })?;
        if attr.key.as_ref() == "w:val" {
            let v = crate::decode_attr_value(&attr).map_err(|err| SpanError::XmlParse {
                offset,
                detail: err.to_string(),
            })?;
            return Ok(Some(v.into_owned()));
        }
    }
    Ok(None)
}

fn parse_grid_val(
    e: &quick_xml::events::BytesStart<'_>,
    offset: usize,
) -> Result<Option<usize>, SpanError> {
    Ok(read_w_val(e, offset)?.and_then(|val| val.trim().parse::<usize>().ok()))
}

fn parse_v_merge_val(
    e: &quick_xml::events::BytesStart<'_>,
    offset: usize,
) -> Result<String, SpanError> {
    let val = read_w_val(e, offset)?.unwrap_or_else(|| "continue".to_string());
    Ok(if val.trim().eq_ignore_ascii_case("restart") {
        "restart".to_string()
    } else {
        "continue".to_string()
    })
}

/// Parses rows, cells, `<w:tcPr>` boundaries, and paragraph spans inside `table_span`
/// while isolating nested `<w:tbl>` elements so outer row/column indices stay exact.
pub fn parse_table_structure(
    doc_xml: &str,
    table_span: ByteSpan,
) -> Result<Vec<TableRowSpan>, SpanError> {
    if table_span.end > doc_xml.len()
        || table_span.start > table_span.end
        || !doc_xml.is_char_boundary(table_span.start)
        || !doc_xml.is_char_boundary(table_span.end)
    {
        return Err(SpanError::InvalidSpan {
            start: table_span.start,
            end: table_span.end,
            len: doc_xml.len(),
        });
    }

    let base = table_span.start;
    let tbl_xml = table_span.slice(doc_xml);
    let mut reader = Reader::from_str(tbl_xml);
    reader.config_mut().trim_text(false);

    let mut rows = Vec::new();
    let mut tbl_depth = 0usize;
    let mut tr_depth = 0usize;
    let mut tc_depth = 0usize;
    let mut tr_pr_depth = 0usize;
    let mut tr_pr_change_depth = 0usize;

    let mut cur_row_start: Option<usize> = None;
    let mut cur_cells: Vec<TableCellSpan> = Vec::new();
    let mut cur_grid_col: usize = 0;

    let mut cur_cell_start: Option<usize> = None;
    let mut cur_tc_pr_end: Option<usize> = None;
    let mut tc_pr_depth = 0usize;
    let mut tc_pr_change_depth = 0usize;
    let mut cur_grid_span: usize = 1;
    let mut cur_v_merge: Option<String> = None;
    let mut cur_has_nested_table = false;
    let mut cur_nested_table_spans: Vec<ByteSpan> = Vec::new();
    let mut nested_tbl_start: Option<usize> = None;
    let mut cur_para_spans: Vec<ByteSpan> = Vec::new();
    let mut cur_cell_text = String::new();
    let mut has_para_in_cell = false;

    let mut para_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut cur_para_start = 0usize;
    let mut in_wt = false;
    let mut del_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: base + ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:tbl" {
                    tbl_depth += 1;
                    if tbl_depth == 2 && cur_cell_start.is_some() {
                        cur_has_nested_table = true;
                        nested_tbl_start = Some(base + ev_start);
                    }
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match qn.as_ref() {
                    "w:tr" => {
                        tr_depth += 1;
                        if tr_depth == 1 {
                            cur_row_start = Some(base + ev_start);
                            cur_cells.clear();
                            cur_grid_col = 0;
                            tr_pr_depth = 0;
                            tr_pr_change_depth = 0;
                        }
                    }
                    "w:trPr" if tr_depth == 1 && cur_row_start.is_some() && tc_depth == 0 => {
                        tr_pr_depth += 1;
                    }
                    "w:trPrChange" if tr_depth == 1 && tc_depth == 0 && tr_pr_depth > 0 => {
                        tr_pr_change_depth += 1;
                    }
                    "w:gridBefore"
                        if tr_depth == 1
                            && tc_depth == 0
                            && tr_pr_depth == 1
                            && tr_pr_change_depth == 0 =>
                    {
                        if let Some(n) = parse_grid_val(e, base + ev_start)? {
                            cur_grid_col = cur_grid_col.saturating_add(n);
                        }
                    }
                    "w:tc" => {
                        tc_depth += 1;
                        if tc_depth == 1 {
                            cur_cell_start = Some(base + ev_start);
                            cur_tc_pr_end = None;
                            tc_pr_depth = 0;
                            tc_pr_change_depth = 0;
                            cur_grid_span = 1;
                            cur_v_merge = None;
                            cur_has_nested_table = false;
                            cur_nested_table_spans.clear();
                            nested_tbl_start = None;
                            cur_para_spans.clear();
                            cur_cell_text.clear();
                            has_para_in_cell = false;
                            ppr_depth = 0;
                            in_wt = false;
                            del_depth = 0;
                        }
                    }
                    "w:tcPr" if tc_depth == 1 && cur_cell_start.is_some() && para_depth == 0 => {
                        tc_pr_depth += 1;
                    }
                    "w:tcPrChange" if tc_depth == 1 && tc_pr_depth > 0 => {
                        tc_pr_change_depth += 1;
                    }
                    "w:gridSpan"
                        if tc_depth == 1 && tc_pr_depth == 1 && tc_pr_change_depth == 0 =>
                    {
                        if let Some(n) = parse_grid_val(e, base + ev_start)? {
                            cur_grid_span = n.max(1);
                        }
                    }
                    "w:vMerge" if tc_depth == 1 && tc_pr_depth == 1 && tc_pr_change_depth == 0 => {
                        cur_v_merge = Some(parse_v_merge_val(e, base + ev_start)?);
                    }
                    "w:p" if tc_depth == 1 && cur_cell_start.is_some() => {
                        if para_depth == 0 {
                            cur_para_start = base + ev_start;
                            if has_para_in_cell {
                                cur_cell_text.push('\n');
                            }
                            has_para_in_cell = true;
                        }
                        para_depth += 1;
                    }
                    "w:pPr" if tc_depth == 1 && cur_cell_start.is_some() && para_depth > 0 => {
                        ppr_depth += 1;
                    }
                    "w:br" | "w:cr"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && del_depth == 0
                            && ppr_depth == 0 =>
                    {
                        cur_cell_text.push('\n');
                    }
                    "w:tab"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && del_depth == 0
                            && ppr_depth == 0 =>
                    {
                        cur_cell_text.push('\t');
                    }
                    "w:del" | "w:moveFrom" if tc_depth == 1 && cur_cell_start.is_some() => {
                        del_depth += 1;
                    }
                    "w:t" if tc_depth == 1 && cur_cell_start.is_some() => in_wt = true,
                    "w:noBreakHyphen"
                        if tc_depth == 1 && cur_cell_start.is_some() && del_depth == 0 =>
                    {
                        cur_cell_text.push('\u{2011}');
                    }
                    "w:softHyphen" => {}
                    "w:sym" if tc_depth == 1 && cur_cell_start.is_some() && del_depth == 0 => {
                        if let Some(ch) = crate::index::decode_w_sym_elem(e) {
                            cur_cell_text.push(ch);
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || txbx_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:tbl" {
                    if tbl_depth == 1 && cur_cell_start.is_some() {
                        cur_has_nested_table = true;
                        cur_nested_table_spans.push(ByteSpan {
                            start: base + ev_start,
                            end: base + ev_end,
                        });
                    }
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:tr" if tr_depth == 0 => {
                        let row_idx = rows.len();
                        rows.push(TableRowSpan {
                            row_idx,
                            span: ByteSpan {
                                start: base + ev_start,
                                end: base + ev_end,
                            },
                            cells: Vec::new(),
                        });
                    }
                    "w:gridBefore"
                        if tr_depth == 1
                            && tc_depth == 0
                            && tr_pr_depth == 1
                            && tr_pr_change_depth == 0 =>
                    {
                        if let Some(n) = parse_grid_val(e, base + ev_start)? {
                            cur_grid_col = cur_grid_col.saturating_add(n);
                        }
                    }
                    "w:tc" if tr_depth == 1 && cur_row_start.is_some() && tc_depth == 0 => {
                        let row_idx = rows.len();
                        let col_idx = cur_cells.len();
                        let grid_col = cur_grid_col;
                        cur_grid_col = cur_grid_col.saturating_add(1);
                        cur_cells.push(TableCellSpan {
                            row_idx,
                            col_idx,
                            grid_col,
                            grid_span: 1,
                            v_merge: None,
                            has_nested_table: false,
                            nested_table_spans: Vec::new(),
                            span: ByteSpan {
                                start: base + ev_start,
                                end: base + ev_end,
                            },
                            tc_pr_end: None,
                            paragraph_spans: Vec::new(),
                            text: String::new(),
                        });
                    }
                    "w:tcPr"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && cur_tc_pr_end.is_none()
                            && para_depth == 0
                            && tc_pr_depth == 0
                            && tc_pr_change_depth == 0 =>
                    {
                        cur_tc_pr_end = Some(base + ev_end);
                    }
                    "w:gridSpan"
                        if tc_depth == 1 && tc_pr_depth == 1 && tc_pr_change_depth == 0 =>
                    {
                        if let Some(n) = parse_grid_val(e, base + ev_start)? {
                            cur_grid_span = n.max(1);
                        }
                    }
                    "w:vMerge" if tc_depth == 1 && tc_pr_depth == 1 && tc_pr_change_depth == 0 => {
                        cur_v_merge = Some(parse_v_merge_val(e, base + ev_start)?);
                    }
                    "w:p" if tc_depth == 1 && cur_cell_start.is_some() && para_depth == 0 => {
                        if has_para_in_cell {
                            cur_cell_text.push('\n');
                        }
                        has_para_in_cell = true;
                        cur_para_spans.push(ByteSpan {
                            start: base + ev_start,
                            end: base + ev_end,
                        });
                    }
                    "w:br" | "w:cr"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && del_depth == 0
                            && ppr_depth == 0 =>
                    {
                        cur_cell_text.push('\n');
                    }
                    "w:tab"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && del_depth == 0
                            && ppr_depth == 0 =>
                    {
                        cur_cell_text.push('\t');
                    }
                    "w:noBreakHyphen"
                        if tc_depth == 1 && cur_cell_start.is_some() && del_depth == 0 =>
                    {
                        cur_cell_text.push('\u{2011}');
                    }
                    "w:softHyphen" => {}
                    "w:sym" if tc_depth == 1 && cur_cell_start.is_some() && del_depth == 0 => {
                        if let Some(ch) = crate::index::decode_w_sym_elem(e) {
                            cur_cell_text.push(ch);
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(ref e) => {
                if fallback_depth == 0
                    && txbx_depth == 0
                    && tbl_depth == 1
                    && tc_depth == 1
                    && cur_cell_start.is_some()
                    && in_wt
                    && del_depth == 0
                {
                    cur_cell_text.push_str(&e.xml10_content());
                }
            }
            Event::CData(ref e) => {
                if fallback_depth == 0
                    && txbx_depth == 0
                    && tbl_depth == 1
                    && tc_depth == 1
                    && cur_cell_start.is_some()
                    && in_wt
                    && del_depth == 0
                {
                    cur_cell_text.push_str(e.as_ref());
                }
            }
            Event::GeneralRef(ref e) => {
                let t = crate::decode_general_ref(e).map_err(|err| SpanError::XmlParse {
                    offset: base + ev_start,
                    detail: err.to_string(),
                })?;
                if fallback_depth == 0
                    && txbx_depth == 0
                    && tbl_depth == 1
                    && tc_depth == 1
                    && cur_cell_start.is_some()
                    && in_wt
                    && del_depth == 0
                {
                    cur_cell_text.push_str(&t);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:tbl" => {
                        if tbl_depth == 2 && cur_cell_start.is_some() {
                            if let Some(ns) = nested_tbl_start.take() {
                                cur_nested_table_spans.push(ByteSpan {
                                    start: ns,
                                    end: base + ev_end,
                                });
                            }
                        }
                        tbl_depth = tbl_depth.saturating_sub(1);
                    }
                    _ if tbl_depth != 1 => {}
                    "w:trPrChange" if tr_depth == 1 && tc_depth == 0 && tr_pr_change_depth > 0 => {
                        tr_pr_change_depth -= 1;
                    }
                    "w:trPr" if tr_depth == 1 && tc_depth == 0 && tr_pr_depth > 0 => {
                        tr_pr_depth -= 1;
                    }
                    "w:t" if tc_depth == 1 => in_wt = false,
                    "w:del" | "w:moveFrom" if tc_depth == 1 => {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:tcPrChange" if tc_depth == 1 && tc_pr_change_depth > 0 => {
                        tc_pr_change_depth -= 1;
                    }
                    "w:tcPr"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && para_depth == 0
                            && tc_pr_depth > 0 =>
                    {
                        tc_pr_depth -= 1;
                        if tc_pr_depth == 0 && tc_pr_change_depth == 0 && cur_tc_pr_end.is_none() {
                            cur_tc_pr_end = Some(base + ev_end);
                        }
                    }
                    "w:pPr"
                        if tc_depth == 1
                            && cur_cell_start.is_some()
                            && para_depth > 0
                            && ppr_depth > 0 =>
                    {
                        ppr_depth -= 1;
                    }
                    "w:p" if tc_depth == 1 && cur_cell_start.is_some() && para_depth > 0 => {
                        para_depth -= 1;
                        if para_depth == 0 {
                            cur_para_spans.push(ByteSpan {
                                start: cur_para_start,
                                end: base + ev_end,
                            });
                        }
                    }
                    "w:tc" => {
                        if tc_depth == 1 {
                            if let Some(c_start) = cur_cell_start.take() {
                                tc_pr_depth = 0;
                                tc_pr_change_depth = 0;
                                ppr_depth = 0;
                                in_wt = false;
                                del_depth = 0;
                                has_para_in_cell = false;
                                let row_idx = rows.len();
                                let col_idx = cur_cells.len();
                                let span_width = cur_grid_span.max(1);
                                let grid_col = cur_grid_col;
                                cur_grid_col = cur_grid_col.saturating_add(span_width);
                                cur_cells.push(TableCellSpan {
                                    row_idx,
                                    col_idx,
                                    grid_col,
                                    grid_span: cur_grid_span,
                                    v_merge: cur_v_merge.take(),
                                    has_nested_table: cur_has_nested_table,
                                    nested_table_spans: std::mem::take(&mut cur_nested_table_spans),
                                    span: ByteSpan {
                                        start: c_start,
                                        end: base + ev_end,
                                    },
                                    tc_pr_end: cur_tc_pr_end.take(),
                                    paragraph_spans: std::mem::take(&mut cur_para_spans),
                                    text: cur_cell_text.trim_end_matches('\n').to_string(),
                                });
                                cur_grid_span = 1;
                                cur_has_nested_table = false;
                                cur_cell_text.clear();
                            }
                        }
                        tc_depth = tc_depth.saturating_sub(1);
                    }
                    "w:tr" => {
                        if tr_depth == 1 {
                            if let Some(r_start) = cur_row_start.take() {
                                let row_idx = rows.len();
                                rows.push(TableRowSpan {
                                    row_idx,
                                    span: ByteSpan {
                                        start: r_start,
                                        end: base + ev_end,
                                    },
                                    cells: std::mem::take(&mut cur_cells),
                                });
                            }
                            cur_grid_col = 0;
                            tc_depth = 0;
                            tr_pr_depth = 0;
                            tr_pr_change_depth = 0;
                        }
                        tr_depth = tr_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocumentIndex;

    #[test]
    fn parses_grid_span_and_v_merge_with_defaults() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Merged</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:tcPr><w:tcW w:w="1200"/></w:tcPr><w:p><w:r><w:t>Right</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>"#,
            r#"<w:tc><w:tcPr><w:vMerge w:val="continue"/></w:tcPr><w:p><w:r><w:t>B2</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>C2</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].cells[0].col_idx, 0);
        assert_eq!(rows[0].cells[0].grid_col, 0);
        assert_eq!(rows[0].cells[0].grid_span, 2);
        assert_eq!(rows[0].cells[0].v_merge.as_deref(), Some("restart"));
        assert_eq!(rows[0].cells[1].col_idx, 1);
        assert_eq!(rows[0].cells[1].grid_col, 2);
        assert_eq!(rows[0].cells[1].grid_span, 1);
        assert_eq!(rows[0].cells[1].v_merge, None);
        assert_eq!(rows[1].cells[0].col_idx, 0);
        assert_eq!(rows[1].cells[0].grid_col, 0);
        assert_eq!(rows[1].cells[0].grid_span, 1);
        assert_eq!(rows[1].cells[0].v_merge.as_deref(), Some("continue"));
        assert_eq!(rows[1].cells[1].col_idx, 1);
        assert_eq!(rows[1].cells[1].grid_col, 1);
        assert_eq!(rows[1].cells[1].v_merge.as_deref(), Some("continue"));
        assert_eq!(rows[1].cells[2].col_idx, 2);
        assert_eq!(rows[1].cells[2].grid_col, 2);
        assert_eq!(rows[1].cells[2].v_merge, None);
    }

    #[test]
    fn tracks_grid_col_across_merged_and_unmerged_rows() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Span2</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:gridSpan w:val="3"/><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Span3</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>D2</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>B3</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>C3</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>D3</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 3);

        // Row 0: gridSpan=2 at grid_col 0, followed by unmerged cells at grid_col 2 and 3.
        assert_eq!(rows[0].cells[0].col_idx, 0);
        assert_eq!(rows[0].cells[0].grid_col, 0);
        assert_eq!(rows[0].cells[0].grid_span, 2);
        assert_eq!(rows[0].cells[1].col_idx, 1);
        assert_eq!(rows[0].cells[1].grid_col, 2);
        assert_eq!(rows[0].cells[1].grid_span, 1);
        assert_eq!(rows[0].cells[2].col_idx, 2);
        assert_eq!(rows[0].cells[2].grid_col, 3);
        assert_eq!(rows[0].cells[2].grid_span, 1);

        // Row 1: gridSpan=3 + vMerge=restart at grid_col 0, followed by cell at grid_col 3.
        assert_eq!(rows[1].cells[0].col_idx, 0);
        assert_eq!(rows[1].cells[0].grid_col, 0);
        assert_eq!(rows[1].cells[0].grid_span, 3);
        assert_eq!(rows[1].cells[0].v_merge.as_deref(), Some("restart"));
        assert_eq!(rows[1].cells[1].col_idx, 1);
        assert_eq!(rows[1].cells[1].grid_col, 3);
        assert_eq!(rows[1].cells[1].grid_span, 1);
        assert_eq!(rows[1].cells[1].v_merge, None);

        // Row 2: 4 unmerged columns with grid_col == col_idx.
        assert_eq!(rows[2].cells.len(), 4);
        assert_eq!(rows[2].cells[0].v_merge.as_deref(), Some("continue"));
        for (i, cell) in rows[2].cells.iter().enumerate() {
            assert_eq!(cell.col_idx, i);
            assert_eq!(cell.grid_col, i);
            assert_eq!(cell.grid_span, 1);
        }
    }

    #[test]
    fn nested_table_and_nested_tc_do_not_corrupt_outer_grid_col() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr>"#,
            r#"<w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val="3"/></w:tcPr><w:p><w:r><w:t>In1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>In2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>Out1</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Out2</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let outer = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(outer.len(), 1);
        assert_eq!(outer[0].cells.len(), 2);
        assert_eq!(outer[0].cells[0].col_idx, 0);
        assert_eq!(outer[0].cells[0].grid_col, 0);
        assert_eq!(outer[0].cells[0].grid_span, 2);
        assert_eq!(outer[0].cells[1].col_idx, 1);
        assert_eq!(outer[0].cells[1].grid_col, 2);
        assert_eq!(outer[0].cells[1].grid_span, 1);

        let inner = parse_table_structure(doc, idx.tables[1].span).unwrap();
        assert_eq!(inner[0].cells[0].col_idx, 0);
        assert_eq!(inner[0].cells[0].grid_col, 0);
        assert_eq!(inner[0].cells[0].grid_span, 3);
        assert_eq!(inner[0].cells[1].col_idx, 1);
        assert_eq!(inner[0].cells[1].grid_col, 3);
        assert_eq!(inner[0].cells[1].grid_span, 1);
    }

    #[test]
    fn parses_nested_table_cell_flags_without_double_counting_outer_paragraphs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Before</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Inner2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>After</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Sibling</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let outer_rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(outer_rows.len(), 1);
        assert_eq!(outer_rows[0].cells.len(), 2);
        let c0 = &outer_rows[0].cells[0];
        assert!(c0.has_nested_table);
        assert_eq!(c0.nested_table_spans.len(), 1);
        assert_eq!(c0.paragraph_spans.len(), 2);
        assert_eq!(c0.text, "Before\nAfter");
        assert!(!outer_rows[0].cells[1].has_nested_table);

        let inner_rows = parse_table_structure(doc, idx.tables[1].span).unwrap();
        assert_eq!(inner_rows.len(), 1);
        assert_eq!(inner_rows[0].cells.len(), 2);
        assert_eq!(inner_rows[0].cells[0].text, "Inner1");
        assert_eq!(inner_rows[0].cells[1].text, "Inner2");
    }

    #[test]
    fn extracts_sym_nobreak_hyphen_soft_hyphen_and_cjk_in_table_cells() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>温度</w:t><w:noBreakHyphen/><w:t>指数</w:t><w:softHyphen/><w:sym w:font="Symbol" w:char="F061"/><w:sym w:font="Symbol" w:char="F0B1"></w:sym><w:t>0.5</w:t></w:r>"#,
            r#"<w:del w:id="1" w:author="Ed"><w:r><w:sym w:font="Symbol" w:char="F062"/></w:r></w:del></w:p></w:tc>"#,
            r#"</w:tr></w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0].text, "温度\u{2011}指数α±0.5");
    }

    #[test]
    fn handles_tc_pr_change_mc_fallback_and_move_from_in_cells() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            // Cell 0: <w:tcPr> containing <w:tcPrChange><w:tcPr>...</w:tcPr></w:tcPrChange>
            r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/><w:tcPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:tcPr><w:gridSpan w:val="5"/><w:vMerge w:val="continue"/></w:tcPr></w:tcPrChange><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>C0</w:t></w:r></w:p></w:tc>"#,
            // Cell 1: <w:tcPr> containing <w:tcPrChange><w:tcPr/></w:tcPrChange>
            r#"<w:tc><w:tcPr><w:tcPrChange w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:tcPr/></w:tcPrChange><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>C1</w:t></w:r></w:p></w:tc>"#,
            // Cell 2: self-closing <w:tcPr/>, <mc:Fallback>, and <w:moveFrom>
            r#"<w:tc><w:tcPr/><w:p><w:r><w:t>Keep</w:t></w:r><w:moveFrom w:id="3" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Moved</w:t><w:noBreakHyphen/><w:sym w:font="Symbol" w:char="F061"/></w:r></w:moveFrom><mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>Choice</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>Fallback</w:t></w:r></mc:Fallback></mc:AlternateContent></w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:p><w:r><w:t>Second</w:t></w:r></w:p></mc:Choice><mc:Fallback><w:tbl><w:tr><w:tc><w:p><w:r><w:t>FbTbl</w:t></w:r></w:p></w:tc></w:tr></w:tbl></mc:Fallback></mc:AlternateContent></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells.len(), 3);

        let c0 = &rows[0].cells[0];
        assert_eq!(c0.grid_col, 0);
        assert_eq!(c0.grid_span, 2);
        assert_eq!(c0.v_merge.as_deref(), Some("restart"));
        assert_eq!(c0.tc_pr_end, doc.find("<w:p><w:r><w:t>C0"));

        let c1 = &rows[0].cells[1];
        assert_eq!(c1.grid_col, 2);
        assert_eq!(c1.grid_span, 1);
        assert_eq!(c1.v_merge.as_deref(), Some("restart"));
        assert_eq!(c1.tc_pr_end, doc.find("<w:p><w:r><w:t>C1"));

        let c2 = &rows[0].cells[2];
        assert_eq!(c2.grid_col, 3);
        assert_eq!(c2.grid_span, 1);
        assert_eq!(c2.tc_pr_end, doc.find("<w:p><w:r><w:t>Keep"));
        assert!(!c2.has_nested_table);
        assert_eq!(c2.paragraph_spans.len(), 2);
        assert_eq!(c2.text, "KeepChoice\nSecond");
    }

    #[test]
    fn table_cells_ignore_ppr_tab_stops_while_preserving_inline_tabs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:pPr><w:tabs><w:tab w:val="right" w:pos="9000"/><w:tab w:val="center" w:pos="4500"></w:tab></w:tabs></w:pPr><w:r><w:t>CellA</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr></w:pPrChange></w:pPr><w:r><w:tab/></w:r><w:r><w:t>CellB</w:t></w:r><w:r><w:tab></w:tab></w:r><w:r><w:t>End</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:pPr/><w:r><w:tab/></w:r><w:r><w:t>CellC</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0].text, "CellA");
        assert_eq!(rows[0].cells[1].text, "\tCellB\tEnd");
        assert_eq!(rows[0].cells[2].text, "\tCellC");
    }

    #[test]
    fn issue_424_table_handles_grid_before_empty_cells_rows_cdata_txbx_vmerge_and_boundaries() {
        // 1. w:gridBefore (ignoring w:trPrChange), self-closing <w:tr/> and <w:tc/>,
        //    paired <w:br></w:br>, trimmed <w:vMerge w:val=" restart "/>, CDATA,
        //    preserved blank middle <w:p/>, and floating <w:txbxContent> isolation.
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:trPr><w:gridBefore w:val="2"/><w:trPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:trPr><w:gridBefore w:val="5"/></w:trPr></w:trPrChange></w:trPr>"#,
            r#"<w:tc><w:tcPr><w:vMerge w:val=" restart "/></w:tcPr><w:p><w:r><w:t><![CDATA[Cell & <1>]]></w:t><w:br></w:br><w:t>Line2</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc/>"#,
            r#"</w:tr>"#,
            r#"<w:tr/>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>First</w:t></w:r></w:p><w:p/><w:p><w:r><w:t>Third</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>Outer</w:t><w:drawing><wp:inline><wps:txbx><w:txbxContent><w:p><w:r><w:t>FloatText</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>FloatTbl</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:txbxContent></wps:txbx></wp:inline></w:drawing><w:t>End</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 3);

        // Row 0: gridBefore=2 -> first cell at grid_col 2, second self-closing <w:tc/> at grid_col 3
        assert_eq!(rows[0].cells.len(), 2);
        assert_eq!(rows[0].cells[0].grid_col, 2);
        assert_eq!(rows[0].cells[0].v_merge.as_deref(), Some("restart"));
        assert_eq!(rows[0].cells[0].text, "Cell & <1>\nLine2");
        assert_eq!(rows[0].cells[1].col_idx, 1);
        assert_eq!(rows[0].cells[1].grid_col, 3);
        assert_eq!(rows[0].cells[1].grid_span, 1);
        assert_eq!(rows[0].cells[1].text, "");
        assert!(rows[0].cells[1].paragraph_spans.is_empty());

        // Row 1: self-closing <w:tr/>
        assert_eq!(rows[1].row_idx, 1);
        assert!(rows[1].cells.is_empty());

        // Row 2: preserved blank middle <w:p/> and floating <w:txbxContent> isolation
        assert_eq!(rows[2].row_idx, 2);
        assert_eq!(rows[2].cells[0].grid_col, 0);
        assert_eq!(rows[2].cells[0].paragraph_spans.len(), 3);
        assert_eq!(rows[2].cells[0].text, "First\n\nThird");

        assert_eq!(rows[2].cells[1].text, "OuterEnd");
        assert_eq!(rows[2].cells[1].paragraph_spans.len(), 1);
        assert!(!rows[2].cells[1].has_nested_table);
        assert!(rows[2].cells[1].nested_table_spans.is_empty());

        // 2. UTF-8 char-boundary safety: slicing mid-character returns InvalidSpan without panic.
        let utf8_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr><w:tc><w:p><w:r><w:t>中文</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#;
        let mid_char = utf8_doc.find("中文").unwrap() + 1;
        let err = parse_table_structure(
            utf8_doc,
            ByteSpan {
                start: mid_char,
                end: utf8_doc.len(),
            },
        )
        .unwrap_err();
        assert!(matches!(err, SpanError::InvalidSpan { .. }));

        // 3. Invalid XML entity error propagation (both text and attribute).
        let bad_entity_text = r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>&unknownEntity;</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let err_text = parse_table_structure(
            bad_entity_text,
            ByteSpan {
                start: 0,
                end: bad_entity_text.len(),
            },
        )
        .unwrap_err();
        assert!(matches!(err_text, SpanError::XmlParse { .. }));

        let bad_entity_attr = r#"<w:tbl><w:tr><w:tc><w:tcPr><w:vMerge w:val="&unknownAttr;"/></w:tcPr><w:p/></w:tc></w:tr></w:tbl>"#;
        let err_attr = parse_table_structure(
            bad_entity_attr,
            ByteSpan {
                start: 0,
                end: bad_entity_attr.len(),
            },
        )
        .unwrap_err();
        assert!(matches!(err_attr, SpanError::XmlParse { .. }));
    }
}
