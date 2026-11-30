use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::SpanError;

/// Exact UTF-8 byte interval `[start, end)` inside `word/document.xml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteSpan {
    pub start: usize,
    pub end: usize,
}

impl ByteSpan {
    pub fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(self) -> bool {
        self.start >= self.end
    }

    pub fn slice<'a>(self, source: &'a str) -> &'a str {
        &source[self.start..self.end]
    }
}

/// Metadata for a single `<w:p>` paragraph in document order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParagraphSpan {
    pub index: usize,
    pub span: ByteSpan,
    pub p_pr_end: Option<usize>,
    pub in_table: bool,
    pub in_textbox: bool,
    pub table_idx: Option<usize>,
    pub row_idx: Option<usize>,
    pub col_idx: Option<usize>,
    pub para_id: Option<String>,
    pub style: Option<String>,
    pub plain_text: String,
    pub final_text: String,
    pub original_text: String,
    pub has_math: bool,
    pub has_citations: bool,
    pub has_revisions: bool,
    pub has_comments: bool,
    pub has_drawings: bool,
}

/// Metadata for a `<w:tbl>` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableSpan {
    pub index: usize,
    pub span: ByteSpan,
    pub rows: usize,
    pub cols: usize,
}

/// Unmatched or duplicate `<w:fldChar>` encountered while pairing complex fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanFldChar {
    /// One of `"unclosed_begin"`, `"stray_separate"`, `"duplicate_separate"`, or `"unmatched_end"`.
    pub kind: String,
    pub fld_char_type: String,
    pub run_span: ByteSpan,
    pub para_idx: Option<usize>,
}

/// Metadata for a complex Word field (`begin` .. `separate` .. `end`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldSpan {
    pub index: usize,
    pub begin_run_span: ByteSpan,
    pub separate_run_span: Option<ByteSpan>,
    pub end_run_span: Option<ByteSpan>,
    pub full_span: ByteSpan,
    pub para_idx: Option<usize>,
    pub end_para_idx: Option<usize>,
    pub instr_text: String,
    pub display_text: String,
    pub balanced: bool,
    pub in_revision: bool,
}

/// Metadata for `<m:oMath>` / `<m:oMathPara>` elements.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MathSpan {
    pub index: usize,
    pub span: ByteSpan,
    pub is_display: bool,
    pub para_idx: Option<usize>,
    pub wrapped_in_revision: bool,
    pub contains_slash_text: bool,
}

/// Revision statistics across the document body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RevisionStats {
    pub ins_count: usize,
    pub del_count: usize,
    pub move_from_count: usize,
    pub move_to_count: usize,
    pub tbl_grid_change_count: usize,
    pub duplicate_rev_ids: Vec<String>,
    pub unpaired_move_markers: Vec<String>,
    pub max_id: u64,
    pub authors: Vec<String>,
}

/// Comment anchor reference found inside `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentRef {
    pub id: String,
    pub para_idx: Option<usize>,
}

/// Bookmark range (`<w:bookmarkStart>` .. `<w:bookmarkEnd>`) inside an XML part.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookmarkSpan {
    pub id: String,
    pub name: String,
    pub para_idx: Option<usize>,
    pub start_span: ByteSpan,
    pub end_span: Option<ByteSpan>,
}

/// Complete byte-span index over `word/document.xml` (or header/footer/note parts).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentIndex {
    pub root_open_tag_span: ByteSpan,
    pub namespaces: Vec<(String, String)>,
    pub mc_ignorable: Vec<String>,
    pub ignorable_ok: bool,
    pub missing_ignorable_prefixes: Vec<String>,
    pub paragraphs: Vec<ParagraphSpan>,
    pub tables: Vec<TableSpan>,
    pub fields: Vec<FieldSpan>,
    #[serde(default)]
    pub orphan_fld_chars: Vec<OrphanFldChar>,
    pub simple_fields_count: usize,
    pub sdt_citation_spans: Vec<ByteSpan>,
    pub math_spans: Vec<MathSpan>,
    pub revision_stats: RevisionStats,
    pub comment_refs: Vec<CommentRef>,
    pub bookmarks: Vec<BookmarkSpan>,
    pub drawing_count: usize,
}

#[derive(Debug)]
struct ActivePara {
    index: usize,
    start: usize,
    ppr_depth: usize,
    p_pr_end: Option<usize>,
    in_table: bool,
    in_textbox: bool,
    table_idx: Option<usize>,
    row_idx: Option<usize>,
    col_idx: Option<usize>,
    para_id: Option<String>,
    style: Option<String>,
    plain_text: String,
    final_text: String,
    original_text: String,
    has_math: bool,
    has_citations: bool,
    has_revisions: bool,
    has_comments: bool,
    has_drawings: bool,
}

#[derive(Debug)]
struct ActiveTable {
    index: usize,
    start: usize,
    rows: usize,
    current_row_cols: usize,
    max_cols: usize,
}

#[derive(Debug)]
struct ActiveRun {
    start: usize,
    is_fld_char_begin: bool,
    is_fld_char_separate: bool,
    is_fld_char_end: bool,
    has_instr_text: bool,
}

#[derive(Debug)]
struct ActiveField {
    index: usize,
    begin_run_span: ByteSpan,
    separate_run_span: Option<ByteSpan>,
    para_idx: Option<usize>,
    instr_text: String,
    display_text: String,
    in_revision: bool,
}

#[derive(Debug)]
struct ActiveMath {
    index: usize,
    start: usize,
    is_display: bool,
    para_idx: Option<usize>,
    wrapped_in_revision: bool,
    contains_slash_text: bool,
}

#[derive(Debug)]
struct ActiveSdt {
    start: usize,
    is_citation: bool,
}

fn attr_str(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    String::from_utf8_lossy(&attr.value).into_owned()
}

fn push_unique(vec: &mut Vec<String>, val: String) {
    if !val.is_empty() && !vec.iter().any(|existing| existing == &val) {
        vec.push(val);
    }
}

fn extract_w_id(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == b"w:id" {
            let v = attr_str(&attr);
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

fn record_revision_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    seen_rev_ids: &mut std::collections::HashSet<String>,
    stats: &mut RevisionStats,
) -> Option<String> {
    let mut rev_id = None;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            b"w:id" => {
                let id_str = attr_str(&attr);
                if let Ok(id_num) = id_str.parse::<u64>() {
                    stats.max_id = stats.max_id.max(id_num);
                }
                if !id_str.is_empty() && !seen_rev_ids.insert(id_str.clone()) {
                    push_unique(&mut stats.duplicate_rev_ids, id_str.clone());
                }
                rev_id = Some(id_str);
            }
            b"w:author" => {
                push_unique(&mut stats.authors, attr_str(&attr));
            }
            _ => {}
        }
    }
    rev_id
}

impl DocumentIndex {
    /// Parses `word/document.xml` in a single zero-copy forward pass and records
    /// exact UTF-8 byte intervals without modifying or re-serializing anything.
    pub fn parse(xml: &str) -> Result<Self, SpanError> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);

        let mut root_open_tag_span = ByteSpan { start: 0, end: 0 };
        let mut found_root = false;
        let mut namespaces = Vec::new();
        let mut mc_ignorable = Vec::new();

        let mut paragraphs = Vec::new();
        let mut tables = Vec::new();
        let mut fields = Vec::new();
        let mut orphan_fld_chars = Vec::new();
        let mut simple_fields_count = 0usize;
        let mut sdt_citation_spans = Vec::new();
        let mut math_spans = Vec::new();
        let mut revision_stats = RevisionStats::default();
        let mut comment_refs = Vec::new();
        let mut bookmarks: Vec<BookmarkSpan> = Vec::new();
        let mut drawing_count = 0usize;

        let mut p_stack: Vec<ActivePara> = Vec::new();
        let mut tbl_stack: Vec<ActiveTable> = Vec::new();
        let mut field_stack: Vec<ActiveField> = Vec::new();
        let mut math_stack: Vec<ActiveMath> = Vec::new();
        let mut sdt_stack: Vec<ActiveSdt> = Vec::new();
        let mut next_para_idx = 0usize;
        let mut next_table_idx = 0usize;
        let mut next_field_idx = 0usize;
        let mut next_math_idx = 0usize;

        let mut current_run: Option<ActiveRun> = None;
        let mut ins_depth = 0usize;
        let mut del_depth = 0usize;
        let mut txbx_depth = 0usize;
        let mut fallback_depth = 0usize;
        let mut in_text = false;
        let mut in_del_text = false;
        let mut in_instr_text = false;
        let mut in_math_text = false;
        let mut seen_rev_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut open_move_from_ranges: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut open_move_to_ranges: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        loop {
            let ev_start = reader.buffer_position() as usize;
            let event = reader.read_event().map_err(|e| SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
            let ev_end = reader.buffer_position() as usize;

            match event {
                Event::Eof => break,
                Event::Start(ref e) => {
                    let qn = e.name();
                    let qname = qn.as_ref();

                    if qname == b"mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }

                    if !found_root
                        && matches!(
                            qname,
                            b"w:document"
                                | b"w:hdr"
                                | b"w:ftr"
                                | b"w:footnotes"
                                | b"w:endnotes"
                                | b"w:comments"
                        )
                    {
                        found_root = true;
                        root_open_tag_span = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        for attr in e.attributes().flatten() {
                            let k = attr.key.as_ref();
                            let v = attr_str(&attr);
                            if let Some(prefix) = k.strip_prefix(b"xmlns:") {
                                namespaces.push((
                                    String::from_utf8_lossy(prefix).into_owned(),
                                    v,
                                ));
                            } else if k == b"xmlns" {
                                namespaces.push((String::new(), v));
                            } else if k == b"mc:Ignorable" {
                                mc_ignorable =
                                    v.split_whitespace().map(|s| s.to_string()).collect();
                            }
                        }
                    }

                    match qname {
                        b"w:txbxContent" => {
                            txbx_depth += 1;
                        }
                        b"w:tbl" => {
                            let idx = next_table_idx;
                            next_table_idx += 1;
                            tbl_stack.push(ActiveTable {
                                index: idx,
                                start: ev_start,
                                rows: 0,
                                current_row_cols: 0,
                                max_cols: 0,
                            });
                        }
                        b"w:tr" => {
                            if let Some(t) = tbl_stack.last_mut() {
                                t.rows += 1;
                                t.current_row_cols = 0;
                            }
                        }
                        b"w:tc" => {
                            if let Some(t) = tbl_stack.last_mut() {
                                t.current_row_cols += 1;
                                if t.current_row_cols > t.max_cols {
                                    t.max_cols = t.current_row_cols;
                                }
                            }
                        }
                        b"w:p" => {
                            let in_table = !tbl_stack.is_empty();
                            let in_textbox = txbx_depth > 0;
                            let mut para_id = None;
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w14:paraId"
                                    || attr.key.local_name().as_ref() == b"paraId"
                                {
                                    para_id = Some(attr_str(&attr));
                                }
                            }
                            let (table_idx, row_idx, col_idx) = if let Some(t) = tbl_stack.last() {
                                (
                                    Some(t.index),
                                    Some(t.rows.saturating_sub(1)),
                                    Some(t.current_row_cols.saturating_sub(1)),
                                )
                            } else {
                                (None, None, None)
                            };
                            let idx = next_para_idx;
                            next_para_idx += 1;
                            p_stack.push(ActivePara {
                                index: idx,
                                start: ev_start,
                                ppr_depth: 0,
                                p_pr_end: None,
                                in_table,
                                in_textbox,
                                table_idx,
                                row_idx,
                                col_idx,
                                para_id,
                                style: None,
                                plain_text: String::new(),
                                final_text: String::new(),
                                original_text: String::new(),
                                has_math: false,
                                has_citations: false,
                                has_revisions: false,
                                has_comments: false,
                                has_drawings: false,
                            });
                        }
                        b"w:pPr" => {
                            if let Some(p) = p_stack.last_mut() {
                                p.ppr_depth += 1;
                            }
                        }
                        b"w:ins" => {
                            ins_depth += 1;
                            revision_stats.ins_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:del" => {
                            del_depth += 1;
                            revision_stats.del_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveFrom" => {
                            del_depth += 1;
                            revision_stats.move_from_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveTo" => {
                            ins_depth += 1;
                            revision_stats.move_to_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveFromRangeStart" => {
                            if let Some(id) =
                                record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats)
                            {
                                open_move_from_ranges.insert(id);
                            }
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveFromRangeEnd" => {
                            if let Some(id) = extract_w_id(e) {
                                if !open_move_from_ranges.remove(&id) {
                                    revision_stats
                                        .unpaired_move_markers
                                        .push(format!("moveFromRangeEnd:{id}"));
                                }
                            }
                        }
                        b"w:moveToRangeStart" => {
                            if let Some(id) =
                                record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats)
                            {
                                open_move_to_ranges.insert(id);
                            }
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveToRangeEnd" => {
                            if let Some(id) = extract_w_id(e) {
                                if !open_move_to_ranges.remove(&id) {
                                    revision_stats
                                        .unpaired_move_markers
                                        .push(format!("moveToRangeEnd:{id}"));
                                }
                            }
                        }
                        b"w:tblGridChange" => {
                            revision_stats.tbl_grid_change_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                        }
                        b"w:rPrChange"
                        | b"w:pPrChange"
                        | b"w:sectPrChange"
                        | b"w:tblPrChange"
                        | b"w:tcPrChange"
                        | b"w:trPrChange" => {
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                        }
                        b"w:r" => {
                            current_run = Some(ActiveRun {
                                start: ev_start,
                                is_fld_char_begin: false,
                                is_fld_char_separate: false,
                                is_fld_char_end: false,
                                has_instr_text: false,
                            });
                        }
                        b"w:t" => {
                            in_text = true;
                        }
                        b"w:delText" => {
                            in_del_text = true;
                        }
                        b"w:instrText" => {
                            in_instr_text = true;
                            if let Some(r) = current_run.as_mut() {
                                r.has_instr_text = true;
                            }
                        }
                        b"w:fldChar" => {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w:fldCharType" {
                                    let val = attr_str(&attr);
                                    if let Some(r) = current_run.as_mut() {
                                        match val.as_str() {
                                            "begin" => r.is_fld_char_begin = true,
                                            "separate" => r.is_fld_char_separate = true,
                                            "end" => r.is_fld_char_end = true,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        b"w:fldSimple" => {
                            simple_fields_count += 1;
                            if let Some(p) = p_stack.last_mut() {
                                p.has_citations = true;
                            }
                        }
                        b"w:sdt" => {
                            sdt_stack.push(ActiveSdt {
                                start: ev_start,
                                is_citation: false,
                            });
                        }
                        b"m:oMathPara" => {
                            let para_idx = p_stack.last().map(|p| p.index);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_math = true;
                            }
                            let idx = next_math_idx;
                            next_math_idx += 1;
                            math_stack.push(ActiveMath {
                                index: idx,
                                start: ev_start,
                                is_display: true,
                                para_idx,
                                wrapped_in_revision: ins_depth > 0 || del_depth > 0,
                                contains_slash_text: false,
                            });
                        }
                        b"m:oMath" => {
                            // Only open a standalone MathSpan if not already inside m:oMathPara.
                            let inside_para_math = math_stack.last().is_some_and(|m| m.is_display);
                            if !inside_para_math {
                                let para_idx = p_stack.last().map(|p| p.index);
                                if let Some(p) = p_stack.last_mut() {
                                    p.has_math = true;
                                }
                                let idx = next_math_idx;
                                next_math_idx += 1;
                                math_stack.push(ActiveMath {
                                    index: idx,
                                    start: ev_start,
                                    is_display: false,
                                    para_idx,
                                    wrapped_in_revision: ins_depth > 0 || del_depth > 0,
                                    contains_slash_text: false,
                                });
                            }
                        }
                        b"m:t" => {
                            in_math_text = true;
                        }
                        b"w:drawing" => {
                            drawing_count += 1;
                            if let Some(p) = p_stack.last_mut() {
                                p.has_drawings = true;
                            }
                        }
                        b"w:bookmarkStart" => {
                            let mut bm_id = None;
                            let mut bm_name = None;
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    b"w:id" => bm_id = Some(attr_str(&attr)),
                                    b"w:name" => bm_name = Some(attr_str(&attr)),
                                    _ => {}
                                }
                            }
                            if let (Some(id), Some(name)) = (bm_id, bm_name) {
                                bookmarks.push(BookmarkSpan {
                                    id,
                                    name,
                                    para_idx: p_stack.last().map(|p| p.index),
                                    start_span: ByteSpan {
                                        start: ev_start,
                                        end: ev_end,
                                    },
                                    end_span: None,
                                });
                            }
                        }
                        b"w:bookmarkEnd" => {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w:id" {
                                    let id = attr_str(&attr);
                                    if let Some(bm) = bookmarks
                                        .iter_mut()
                                        .rev()
                                        .find(|b| b.id == id && b.end_span.is_none())
                                    {
                                        bm.end_span = Some(ByteSpan {
                                            start: ev_start,
                                            end: ev_end,
                                        });
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth > 0 {
                        continue;
                    }
                    let qn = e.name();
                    let qname = qn.as_ref();

                    match qname {
                        b"w:p" => {
                            let in_table = !tbl_stack.is_empty();
                            let in_textbox = txbx_depth > 0;
                            let mut para_id = None;
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w14:paraId"
                                    || attr.key.local_name().as_ref() == b"paraId"
                                {
                                    para_id = Some(attr_str(&attr));
                                }
                            }
                            let (table_idx, row_idx, col_idx) = if let Some(t) = tbl_stack.last() {
                                (
                                    Some(t.index),
                                    Some(t.rows.saturating_sub(1)),
                                    Some(t.current_row_cols.saturating_sub(1)),
                                )
                            } else {
                                (None, None, None)
                            };
                            let idx = next_para_idx;
                            next_para_idx += 1;
                            paragraphs.push(ParagraphSpan {
                                index: idx,
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                p_pr_end: None,
                                in_table,
                                in_textbox,
                                table_idx,
                                row_idx,
                                col_idx,
                                para_id,
                                style: None,
                                plain_text: String::new(),
                                final_text: String::new(),
                                original_text: String::new(),
                                has_math: false,
                                has_citations: false,
                                has_revisions: false,
                                has_comments: false,
                                has_drawings: false,
                            });
                        }
                        b"w:pStyle" => {
                            if let Some(p) = p_stack.last_mut() {
                                if p.ppr_depth == 1 && p.style.is_none() {
                                    for attr in e.attributes().flatten() {
                                        if attr.key.as_ref() == b"w:val" {
                                            p.style = Some(attr_str(&attr));
                                        }
                                    }
                                }
                            }
                        }
                        b"w:fldChar" => {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w:fldCharType" {
                                    let val = attr_str(&attr);
                                    if let Some(r) = current_run.as_mut() {
                                        match val.as_str() {
                                            "begin" => r.is_fld_char_begin = true,
                                            "separate" => r.is_fld_char_separate = true,
                                            "end" => r.is_fld_char_end = true,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        b"w:tag" => {
                            if let Some(sdt) = sdt_stack.last_mut() {
                                for attr in e.attributes().flatten() {
                                    if attr.key.as_ref() == b"w:val" {
                                        let v = attr_str(&attr);
                                        if v.contains("MENDELEY")
                                            || v.contains("ZOTERO")
                                            || v.contains("CITATION")
                                        {
                                            sdt.is_citation = true;
                                        }
                                    }
                                }
                            }
                        }
                        b"w:commentRangeStart" | b"w:commentReference" => {
                            if let Some(p) = p_stack.last_mut() {
                                p.has_comments = true;
                            }
                            if qname == b"w:commentReference" {
                                for attr in e.attributes().flatten() {
                                    if attr.key.as_ref() == b"w:id" {
                                        comment_refs.push(CommentRef {
                                            id: attr_str(&attr),
                                            para_idx: p_stack.last().map(|p| p.index),
                                        });
                                    }
                                }
                            }
                        }
                        b"w:pPr" => {
                            if let Some(p) = p_stack.last_mut() {
                                p.ppr_depth += 1;
                            }
                        }
                        b"w:ins" => {
                            revision_stats.ins_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:del" => {
                            revision_stats.del_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveFrom" => {
                            revision_stats.move_from_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveTo" => {
                            revision_stats.move_to_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveFromRangeStart" => {
                            if let Some(id) =
                                record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats)
                            {
                                open_move_from_ranges.insert(id);
                            }
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveFromRangeEnd" => {
                            if let Some(id) = extract_w_id(e) {
                                if !open_move_from_ranges.remove(&id) {
                                    revision_stats
                                        .unpaired_move_markers
                                        .push(format!("moveFromRangeEnd:{id}"));
                                }
                            }
                        }
                        b"w:moveToRangeStart" => {
                            if let Some(id) =
                                record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats)
                            {
                                open_move_to_ranges.insert(id);
                            }
                            if let Some(p) = p_stack.last_mut() {
                                p.has_revisions = true;
                            }
                        }
                        b"w:moveToRangeEnd" => {
                            if let Some(id) = extract_w_id(e) {
                                if !open_move_to_ranges.remove(&id) {
                                    revision_stats
                                        .unpaired_move_markers
                                        .push(format!("moveToRangeEnd:{id}"));
                                }
                            }
                        }
                        b"w:tblGridChange" => {
                            revision_stats.tbl_grid_change_count += 1;
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                        }
                        b"w:rPrChange"
                        | b"w:pPrChange"
                        | b"w:sectPrChange"
                        | b"w:tblPrChange"
                        | b"w:tcPrChange"
                        | b"w:trPrChange" => {
                            record_revision_attrs(e, &mut seen_rev_ids, &mut revision_stats);
                        }
                        b"w:br" | b"w:cr" => {
                            if in_del_text || del_depth > 0 {
                                if let Some(p) = p_stack.last_mut() {
                                    p.original_text.push('\n');
                                }
                            } else if let Some(p) = p_stack.last_mut() {
                                p.plain_text.push(' ');
                                p.final_text.push(' ');
                                if ins_depth == 0 {
                                    p.original_text.push(' ');
                                }
                            }
                        }
                        b"w:tab" => {
                            if let Some(p) = p_stack.last_mut() {
                                if del_depth == 0 {
                                    p.plain_text.push('\t');
                                    p.final_text.push('\t');
                                }
                                if ins_depth == 0 {
                                    p.original_text.push('\t');
                                }
                            }
                        }
                        b"w:bookmarkStart" => {
                            let mut bm_id = None;
                            let mut bm_name = None;
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    b"w:id" => bm_id = Some(attr_str(&attr)),
                                    b"w:name" => bm_name = Some(attr_str(&attr)),
                                    _ => {}
                                }
                            }
                            if let (Some(id), Some(name)) = (bm_id, bm_name) {
                                bookmarks.push(BookmarkSpan {
                                    id,
                                    name,
                                    para_idx: p_stack.last().map(|p| p.index),
                                    start_span: ByteSpan {
                                        start: ev_start,
                                        end: ev_end,
                                    },
                                    end_span: None,
                                });
                            }
                        }
                        b"w:bookmarkEnd" => {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == b"w:id" {
                                    let id = attr_str(&attr);
                                    if let Some(bm) = bookmarks
                                        .iter_mut()
                                        .rev()
                                        .find(|b| b.id == id && b.end_span.is_none())
                                    {
                                        bm.end_span = Some(ByteSpan {
                                            start: ev_start,
                                            end: ev_end,
                                        });
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Event::Text(ref e) => {
                    if fallback_depth > 0 {
                        continue;
                    }
                    let decoded = e.unescape().map_err(|err| SpanError::XmlParse {
                        offset: ev_start,
                        detail: err.to_string(),
                    })?;
                    let txt = decoded.as_ref();

                    if in_instr_text {
                        if let Some(active_f) = field_stack.last_mut() {
                            active_f.instr_text.push_str(txt);
                        }
                    } else if in_del_text {
                        if let Some(p) = p_stack.last_mut() {
                            p.original_text.push_str(txt);
                        }
                    } else if in_text {
                        if let Some(p) = p_stack.last_mut() {
                            if del_depth == 0 {
                                p.plain_text.push_str(txt);
                                p.final_text.push_str(txt);
                            }
                            if ins_depth == 0 {
                                p.original_text.push_str(txt);
                            }
                        }
                        if let Some(active_f) = field_stack.last_mut() {
                            if active_f.separate_run_span.is_some() {
                                active_f.display_text.push_str(txt);
                            }
                        }
                    } else if in_math_text {
                        if txt.contains('/') {
                            if let Some(m) = math_stack.last_mut() {
                                m.contains_slash_text = true;
                            }
                        }
                    }
                }
                Event::End(ref e) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == b"mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }

                    match qname {
                        b"w:txbxContent" => {
                            txbx_depth = txbx_depth.saturating_sub(1);
                        }
                        b"w:t" => in_text = false,
                        b"w:delText" => in_del_text = false,
                        b"w:instrText" => in_instr_text = false,
                        b"m:t" => in_math_text = false,
                        b"w:pPr" => {
                            if let Some(p) = p_stack.last_mut() {
                                p.ppr_depth = p.ppr_depth.saturating_sub(1);
                                if p.ppr_depth == 0 && p.p_pr_end.is_none() {
                                    p.p_pr_end = Some(ev_end);
                                }
                            }
                        }
                        b"w:r" => {
                            if let Some(r) = current_run.take() {
                                let run_span = ByteSpan {
                                    start: r.start,
                                    end: ev_end,
                                };
                                if r.is_fld_char_begin {
                                    if let Some(p) = p_stack.last_mut() {
                                        p.has_citations = true;
                                    }
                                    let idx = next_field_idx;
                                    next_field_idx += 1;
                                    field_stack.push(ActiveField {
                                        index: idx,
                                        begin_run_span: run_span,
                                        separate_run_span: None,
                                        para_idx: p_stack.last().map(|p| p.index),
                                        instr_text: String::new(),
                                        display_text: String::new(),
                                        in_revision: ins_depth > 0 || del_depth > 0,
                                    });
                                } else if r.is_fld_char_separate {
                                    let para_idx = p_stack.last().map(|p| p.index);
                                    if let Some(active_f) = field_stack.last_mut() {
                                        if active_f.separate_run_span.is_some() {
                                            orphan_fld_chars.push(OrphanFldChar {
                                                kind: "duplicate_separate".to_string(),
                                                fld_char_type: "separate".to_string(),
                                                run_span,
                                                para_idx,
                                            });
                                        } else {
                                            active_f.separate_run_span = Some(run_span);
                                        }
                                    } else {
                                        orphan_fld_chars.push(OrphanFldChar {
                                            kind: "stray_separate".to_string(),
                                            fld_char_type: "separate".to_string(),
                                            run_span,
                                            para_idx,
                                        });
                                    }
                                } else if r.is_fld_char_end {
                                    if let Some(active_f) = field_stack.pop() {
                                        let full_span = ByteSpan {
                                            start: active_f.begin_run_span.start,
                                            end: run_span.end,
                                        };
                                        fields.push(FieldSpan {
                                            index: active_f.index,
                                            begin_run_span: active_f.begin_run_span,
                                            separate_run_span: active_f.separate_run_span,
                                            end_run_span: Some(run_span),
                                            full_span,
                                            para_idx: active_f.para_idx,
                                            end_para_idx: p_stack.last().map(|p| p.index),
                                            instr_text: active_f.instr_text,
                                            display_text: active_f.display_text,
                                            balanced: true,
                                            in_revision: active_f.in_revision,
                                        });
                                    } else {
                                        orphan_fld_chars.push(OrphanFldChar {
                                            kind: "unmatched_end".to_string(),
                                            fld_char_type: "end".to_string(),
                                            run_span,
                                            para_idx: p_stack.last().map(|p| p.index),
                                        });
                                    }
                                }
                            }
                        }
                        b"w:ins" | b"w:moveTo" => {
                            ins_depth = ins_depth.saturating_sub(1);
                        }
                        b"w:del" | b"w:moveFrom" => {
                            del_depth = del_depth.saturating_sub(1);
                        }
                        b"w:sdt" => {
                            if let Some(sdt) = sdt_stack.pop() {
                                if sdt.is_citation {
                                    sdt_citation_spans.push(ByteSpan {
                                        start: sdt.start,
                                        end: ev_end,
                                    });
                                    if let Some(p) = p_stack.last_mut() {
                                        p.has_citations = true;
                                    }
                                }
                            }
                        }
                        b"m:oMathPara" => {
                            if let Some(m) = math_stack.pop() {
                                math_spans.push(MathSpan {
                                    index: m.index,
                                    span: ByteSpan {
                                        start: m.start,
                                        end: ev_end,
                                    },
                                    is_display: true,
                                    para_idx: m.para_idx,
                                    wrapped_in_revision: m.wrapped_in_revision,
                                    contains_slash_text: m.contains_slash_text,
                                });
                            }
                        }
                        b"m:oMath" => {
                            if let Some(last) = math_stack.last() {
                                if !last.is_display {
                                    let m = math_stack.pop().unwrap();
                                    math_spans.push(MathSpan {
                                        index: m.index,
                                        span: ByteSpan {
                                            start: m.start,
                                            end: ev_end,
                                        },
                                        is_display: false,
                                        para_idx: m.para_idx,
                                        wrapped_in_revision: m.wrapped_in_revision,
                                        contains_slash_text: m.contains_slash_text,
                                    });
                                }
                            }
                        }
                        b"w:p" => {
                            if let Some(p) = p_stack.pop() {
                                paragraphs.push(ParagraphSpan {
                                    index: p.index,
                                    span: ByteSpan {
                                        start: p.start,
                                        end: ev_end,
                                    },
                                    p_pr_end: p.p_pr_end,
                                    in_table: p.in_table,
                                    in_textbox: p.in_textbox,
                                    table_idx: p.table_idx,
                                    row_idx: p.row_idx,
                                    col_idx: p.col_idx,
                                    para_id: p.para_id,
                                    style: p.style,
                                    plain_text: p.plain_text,
                                    final_text: p.final_text,
                                    original_text: p.original_text,
                                    has_math: p.has_math,
                                    has_citations: p.has_citations,
                                    has_revisions: p.has_revisions,
                                    has_comments: p.has_comments,
                                    has_drawings: p.has_drawings,
                                });
                            }
                        }
                        b"w:tbl" => {
                            if let Some(t) = tbl_stack.pop() {
                                tables.push(TableSpan {
                                    index: t.index,
                                    span: ByteSpan {
                                        start: t.start,
                                        end: ev_end,
                                    },
                                    rows: t.rows,
                                    cols: t.max_cols,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        // Flush any unbalanced fields left on stack so validators catch them.
        for active_f in field_stack {
            let end = active_f
                .separate_run_span
                .map_or(active_f.begin_run_span.end, |s| s.end);
            orphan_fld_chars.push(OrphanFldChar {
                kind: "unclosed_begin".to_string(),
                fld_char_type: "begin".to_string(),
                run_span: active_f.begin_run_span,
                para_idx: active_f.para_idx,
            });
            fields.push(FieldSpan {
                index: active_f.index,
                begin_run_span: active_f.begin_run_span,
                separate_run_span: active_f.separate_run_span,
                end_run_span: None,
                full_span: ByteSpan {
                    start: active_f.begin_run_span.start,
                    end,
                },
                para_idx: active_f.para_idx,
                end_para_idx: None,
                instr_text: active_f.instr_text,
                display_text: active_f.display_text,
                balanced: false,
                in_revision: active_f.in_revision,
            });
        }

        for id in open_move_from_ranges {
            revision_stats
                .unpaired_move_markers
                .push(format!("moveFromRangeStart:{id}"));
        }
        for id in open_move_to_ranges {
            revision_stats
                .unpaired_move_markers
                .push(format!("moveToRangeStart:{id}"));
        }
        revision_stats.unpaired_move_markers.sort();

        paragraphs.sort_by_key(|p| p.index);
        tables.sort_by_key(|t| t.index);
        fields.sort_by_key(|f| f.index);
        orphan_fld_chars.sort_by_key(|o| o.run_span.start);
        math_spans.sort_by_key(|m| m.index);

        let mut missing_ignorable_prefixes = Vec::new();
        for prefix in &mc_ignorable {
            if !namespaces.iter().any(|(ns, _)| ns == prefix) {
                missing_ignorable_prefixes.push(prefix.clone());
            }
        }
        let ignorable_ok = missing_ignorable_prefixes.is_empty();

        Ok(Self {
            root_open_tag_span,
            namespaces,
            mc_ignorable,
            ignorable_ok,
            missing_ignorable_prefixes,
            paragraphs,
            tables,
            fields,
            orphan_fld_chars,
            simple_fields_count,
            sdt_citation_spans,
            math_spans,
            revision_stats,
            comment_refs,
            bookmarks,
            drawing_count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_move_tracking_range_markers_tbl_grid_change_and_duplicate_rev_ids() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:moveFromRangeStart w:id="10" w:author="Alice" w:date="2026-11-01T00:00:00Z" w:name="move1"/><w:moveFrom w:id="11" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>Moved source.</w:t></w:r></w:moveFrom><w:moveFromRangeEnd w:id="10"/></w:p>"#,
            r#"<w:p><w:moveToRangeStart w:id="12" w:author="Alice" w:date="2026-11-01T00:00:00Z" w:name="move1"/><w:moveTo w:id="13" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>Moved source.</w:t></w:r></w:moveTo><w:moveToRangeEnd w:id="12"/></w:p>"#,
            r#"<w:tbl><w:tblGrid><w:gridCol w:w="4500"/><w:tblGridChange w:id="14" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid></w:tblGridChange></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:ins w:id="14" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:t>dup id</w:t></w:r></w:ins><w:moveToRangeStart w:id="15" w:author="Bob" w:date="2026-11-02T00:00:00Z" w:name="orphan"/></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.revision_stats.move_from_count, 1);
        assert_eq!(idx.revision_stats.move_to_count, 1);
        assert_eq!(idx.revision_stats.tbl_grid_change_count, 1);
        assert_eq!(idx.revision_stats.ins_count, 1);
        assert_eq!(idx.revision_stats.max_id, 15);
        assert_eq!(idx.revision_stats.authors, vec!["Alice", "Bob"]);
        assert_eq!(idx.revision_stats.duplicate_rev_ids, vec!["14"]);
        assert_eq!(idx.revision_stats.unpaired_move_markers, vec!["moveToRangeStart:15"]);
        assert_eq!(idx.paragraphs[0].original_text, "Moved source.");
        assert_eq!(idx.paragraphs[0].final_text, "");
        assert_eq!(idx.paragraphs[1].original_text, "");
        assert_eq!(idx.paragraphs[1].final_text, "Moved source.");
    }
}
