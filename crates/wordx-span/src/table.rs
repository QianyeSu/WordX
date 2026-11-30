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

/// Metadata for a single `<w:tc>` table cell with absolute byte offsets into `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableCellSpan {
    pub row_idx: usize,
    pub col_idx: usize,
    pub span: ByteSpan,
    pub tc_pr_end: Option<usize>,
    pub paragraph_spans: Vec<ByteSpan>,
    pub text: String,
}

/// Parses rows, cells, `<w:tcPr>` boundaries, and paragraph spans inside `table_span`
/// while isolating nested `<w:tbl>` elements so outer row/column indices stay exact.
pub fn parse_table_structure(
    doc_xml: &str,
    table_span: ByteSpan,
) -> Result<Vec<TableRowSpan>, SpanError> {
    if table_span.end > doc_xml.len() || table_span.start > table_span.end {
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

    let mut cur_row_start: Option<usize> = None;
    let mut cur_cells: Vec<TableCellSpan> = Vec::new();

    let mut cur_cell_start: Option<usize> = None;
    let mut cur_tc_pr_end: Option<usize> = None;
    let mut cur_para_spans: Vec<ByteSpan> = Vec::new();
    let mut cur_cell_text = String::new();

    let mut para_depth = 0usize;
    let mut cur_para_start = 0usize;
    let mut in_wt = false;
    let mut del_depth = 0usize;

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
                if qn.as_ref() == b"w:tbl" {
                    tbl_depth += 1;
                    continue;
                }
                if tbl_depth != 1 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:tr" => {
                        cur_row_start = Some(base + ev_start);
                        cur_cells.clear();
                    }
                    b"w:tc" => {
                        cur_cell_start = Some(base + ev_start);
                        cur_tc_pr_end = None;
                        cur_para_spans.clear();
                        cur_cell_text.clear();
                    }
                    b"w:p" if cur_cell_start.is_some() => {
                        if para_depth == 0 {
                            cur_para_start = base + ev_start;
                            if !cur_cell_text.is_empty() && !cur_cell_text.ends_with('\n') {
                                cur_cell_text.push('\n');
                            }
                        }
                        para_depth += 1;
                    }
                    b"w:del" if cur_cell_start.is_some() => del_depth += 1,
                    b"w:t" if cur_cell_start.is_some() => in_wt = true,
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if tbl_depth != 1 {
                    continue;
                }
                match e.name().as_ref() {
                    b"w:tcPr" if cur_cell_start.is_some() && cur_tc_pr_end.is_none() => {
                        cur_tc_pr_end = Some(base + ev_end);
                    }
                    b"w:p" if cur_cell_start.is_some() && para_depth == 0 => {
                        if !cur_cell_text.is_empty() && !cur_cell_text.ends_with('\n') {
                            cur_cell_text.push('\n');
                        }
                        cur_para_spans.push(ByteSpan {
                            start: base + ev_start,
                            end: base + ev_end,
                        });
                    }
                    b"w:br" | b"w:cr" if cur_cell_start.is_some() && del_depth == 0 => {
                        cur_cell_text.push('\n');
                    }
                    b"w:tab" if cur_cell_start.is_some() && del_depth == 0 => {
                        cur_cell_text.push('\t');
                    }
                    _ => {}
                }
            }
            Event::Text(ref e) => {
                if tbl_depth == 1 && cur_cell_start.is_some() && in_wt && del_depth == 0 {
                    if let Ok(t) = e.unescape() {
                        cur_cell_text.push_str(&t);
                    }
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
                    b"w:t" => in_wt = false,
                    b"w:del" => del_depth = del_depth.saturating_sub(1),
                    b"w:tcPr" if cur_cell_start.is_some() && cur_tc_pr_end.is_none() => {
                        cur_tc_pr_end = Some(base + ev_end);
                    }
                    b"w:p" if cur_cell_start.is_some() && para_depth > 0 => {
                        para_depth -= 1;
                        if para_depth == 0 {
                            cur_para_spans.push(ByteSpan {
                                start: cur_para_start,
                                end: base + ev_end,
                            });
                        }
                    }
                    b"w:tc" => {
                        if let Some(c_start) = cur_cell_start.take() {
                            let row_idx = rows.len();
                            let col_idx = cur_cells.len();
                            cur_cells.push(TableCellSpan {
                                row_idx,
                                col_idx,
                                span: ByteSpan {
                                    start: c_start,
                                    end: base + ev_end,
                                },
                                tc_pr_end: cur_tc_pr_end.take(),
                                paragraph_spans: std::mem::take(&mut cur_para_spans),
                                text: cur_cell_text.trim_end_matches('\n').to_string(),
                            });
                            cur_cell_text.clear();
                        }
                    }
                    b"w:tr" => {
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
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(rows)
}
