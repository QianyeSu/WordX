use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::{SpanError, decode_attr_lossy};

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
    #[serde(default)]
    pub has_hidden_text: bool,
}

/// Metadata for a `<w:tbl>` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableSpan {
    pub index: usize,
    pub span: ByteSpan,
    pub rows: usize,
    pub cols: usize,
    #[serde(default)]
    pub nesting_depth: usize,
    #[serde(default)]
    pub parent_table_idx: Option<usize>,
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
    #[serde(default)]
    pub fld_data: Option<String>,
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

/// A `<w:p>` paragraph inside a textbox, capturing both its byte span and extracted text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextboxParagraphSpan {
    /// 0-based index within this textbox (`0..paragraphs.len()`).
    pub local_index: usize,
    /// Global paragraph index in `DocumentIndex::paragraphs` (when in Choice or standalone).
    #[serde(default)]
    pub para_idx: Option<usize>,
    /// Exact `<w:p>...</w:p>` UTF-8 byte span.
    pub span: ByteSpan,
    /// Plain text (reflecting non-deleted runs).
    pub text: String,
    /// Original text before Track Changes.
    #[serde(default)]
    pub original_text: String,
    /// Final text after Track Changes.
    #[serde(default)]
    pub final_text: String,
}

/// Metadata and byte spans for a textbox (`<wps:txbx>` / `<v:textbox>` / `<w:txbxContent>`),
/// pairing `<mc:Choice>` and `<mc:Fallback>` branches when inside `<mc:AlternateContent>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextboxSpan {
    /// 0-based textbox index in document order.
    pub index: usize,
    /// Shape/drawing identifier from `<wp:docPr>`, `<wps:cNvPr>`, `<wps:txbx>`, or `<v:shape>`.
    #[serde(default)]
    pub textbox_id: Option<String>,
    /// Shape/drawing name or title from `<wp:docPr>`, `<wps:cNvPr>`, or `<v:shape>`.
    #[serde(default)]
    pub name: Option<String>,
    /// Enclosing `<mc:AlternateContent>` byte span when paired.
    #[serde(default)]
    pub alternate_content_span: Option<ByteSpan>,
    /// `<mc:Choice>` `<wps:txbx>` container span, if present.
    #[serde(default)]
    pub choice_txbx_span: Option<ByteSpan>,
    /// `<w:txbxContent>` span inside Choice (or standalone `<wps:txbx>`), if present.
    #[serde(default)]
    pub choice_content_span: Option<ByteSpan>,
    /// `<mc:Fallback>` `<v:textbox>` (or standalone `<v:textbox>`) container span, if present.
    #[serde(default)]
    pub fallback_textbox_span: Option<ByteSpan>,
    /// `<w:txbxContent>` span inside Fallback `<v:textbox>` (or standalone `<v:textbox>`), if present.
    #[serde(default)]
    pub fallback_content_span: Option<ByteSpan>,
    /// Extracted `<w:p>` paragraphs inside the primary `<w:txbxContent>`.
    #[serde(default)]
    pub paragraphs: Vec<TextboxParagraphSpan>,
    /// Concatenated primary paragraph text joined by `\n`.
    #[serde(default)]
    pub text: String,
    /// Direct `<w:p>` byte spans inside `fallback_content_span`.
    #[serde(default)]
    pub fallback_para_spans: Vec<ByteSpan>,
    /// Concatenated text of the Fallback `<w:txbxContent>` branch, if present.
    #[serde(default)]
    pub fallback_text: Option<String>,
    /// Host paragraph index in `DocumentIndex::paragraphs` containing this textbox, if any.
    #[serde(default)]
    pub host_para_idx: Option<usize>,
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
    #[serde(default)]
    pub textboxes: Vec<TextboxSpan>,
    /// Sparse sorted table of `(para_span.start, cf_sep_stack)` snapshots for
    /// `<w:p>` elements outside `<mc:Fallback>` that open inside one or more
    /// cross-paragraph complex fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incoming_complex_fields: Vec<(usize, Vec<bool>)>,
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
    has_hidden_text: bool,
}

#[derive(Debug)]
struct ActiveTable {
    index: usize,
    start: usize,
    rows: usize,
    current_row_cols: usize,
    max_cols: usize,
    nesting_depth: usize,
    parent_table_idx: Option<usize>,
}

#[derive(Debug)]
struct ActiveRun {
    start: usize,
    begin_field_indices: Vec<usize>,
    sep_field_indices: Vec<usize>,
    end_field_indices: Vec<usize>,
    orphan_indices: Vec<usize>,
    open_begin_field_idx: Option<usize>,
    fld_data: Option<String>,
}

impl ActiveRun {
    fn new(start: usize) -> Self {
        Self {
            start,
            begin_field_indices: Vec::new(),
            sep_field_indices: Vec::new(),
            end_field_indices: Vec::new(),
            orphan_indices: Vec::new(),
            open_begin_field_idx: None,
            fld_data: None,
        }
    }
}

#[derive(Debug)]
struct ActiveField {
    index: usize,
    begin_run_span: ByteSpan,
    separate_run_span: Option<ByteSpan>,
    para_idx: Option<usize>,
    instr_text: String,
    display_text: String,
    fld_data: Option<String>,
    in_revision: bool,
    begin_del_depth: usize,
    txbx_depth: usize,
}

#[derive(Debug)]
struct ActiveSimpleField {
    index: usize,
    open_span: ByteSpan,
    para_idx: Option<usize>,
    instr_text: String,
    display_text: String,
    in_revision: bool,
    txbx_depth: usize,
    complex_depth: usize,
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
    sdt_pr_depth: usize,
    is_citation: bool,
}

#[derive(Debug, Default, Clone)]
struct ShapeMeta {
    id: Option<String>,
    name: Option<String>,
}

#[derive(Debug)]
struct ActiveAlternateContent {
    start: usize,
    host_para_idx: Option<usize>,
    in_fallback: bool,
    textbox_indices: Vec<usize>,
    fallback_matched_count: usize,
}

#[derive(Debug)]
struct ActiveChoiceTextbox {
    tb_idx: usize,
    is_vml_standalone: bool,
    content_start: usize,
    paragraphs: Vec<TextboxParagraphSpan>,
    fallback_para_spans: Vec<ByteSpan>,
}

#[derive(Debug)]
struct ActiveFbPara {
    start: usize,
    ppr_depth: usize,
    plain_text: String,
    original_text: String,
    final_text: String,
}

#[derive(Debug)]
struct ActiveFallbackTxbx {
    content_start: usize,
    textbox_start: Option<usize>,
    p_stack: Vec<ActiveFbPara>,
    para_spans: Vec<ByteSpan>,
    paragraphs: Vec<TextboxParagraphSpan>,
    ins_depth: usize,
    del_depth: usize,
    run_depth: usize,
    rpr_depth: usize,
    in_t: bool,
    in_del_t: bool,
}

impl ActiveFallbackTxbx {
    #[inline]
    fn push_inline_char(&mut self, ch: char) {
        if let Some(p) = self.p_stack.last_mut() {
            if self.del_depth == 0 {
                p.plain_text.push(ch);
                p.final_text.push(ch);
            }
            if self.ins_depth == 0 {
                p.original_text.push(ch);
            }
        }
    }

    #[inline]
    fn handle_inline_char_tag(&mut self, qname: &str, e: &quick_xml::events::BytesStart<'_>) {
        match qname {
            "w:noBreakHyphen" => self.push_inline_char('\u{2011}'),
            "w:sym" => {
                if let Some(ch) = decode_w_sym_elem(e) {
                    self.push_inline_char(ch);
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn push_br_cr(&mut self) {
        if let Some(p) = self.p_stack.last_mut() {
            if self.in_del_t || self.del_depth > 0 {
                p.original_text.push('\n');
            } else {
                p.plain_text.push(' ');
                p.final_text.push(' ');
                if self.ins_depth == 0 {
                    p.original_text.push(' ');
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct FallbackTextboxTracker {
    vml_stack: Vec<ShapeMeta>,
    pending_v_textbox: Option<usize>,
    stack: Vec<ActiveFallbackTxbx>,
    last_matched_tb_idx: Option<usize>,
}

fn is_vml_shape_tag(qname: &str) -> bool {
    matches!(qname, "v:shape" | "v:rect" | "v:roundrect" | "v:oval")
}

impl FallbackTextboxTracker {
    fn handle_start(
        &mut self,
        qname: &str,
        e: &quick_xml::events::BytesStart<'_>,
        ev_start: usize,
    ) {
        if is_vml_shape_tag(qname) {
            self.vml_stack.push(extract_vml_shape_meta(e));
        } else if qname == "v:textbox" {
            self.pending_v_textbox = Some(ev_start);
            self.last_matched_tb_idx = None;
        } else if qname == "w:txbxContent" {
            self.stack.push(ActiveFallbackTxbx {
                content_start: ev_start,
                textbox_start: self.pending_v_textbox.take(),
                p_stack: Vec::new(),
                para_spans: Vec::new(),
                paragraphs: Vec::new(),
                ins_depth: 0,
                del_depth: 0,
                run_depth: 0,
                rpr_depth: 0,
                in_t: false,
                in_del_t: false,
            });
        } else if let Some(active) = self.stack.last_mut() {
            match qname {
                "w:p" => active.p_stack.push(ActiveFbPara {
                    start: ev_start,
                    ppr_depth: 0,
                    plain_text: String::new(),
                    original_text: String::new(),
                    final_text: String::new(),
                }),
                "w:pPr" => {
                    if let Some(p) = active.p_stack.last_mut() {
                        p.ppr_depth += 1;
                    }
                }
                "w:r" => active.run_depth += 1,
                "w:rPr" => active.rpr_depth += 1,
                "w:ins" | "w:moveTo" => active.ins_depth += 1,
                "w:del" | "w:moveFrom" => active.del_depth += 1,
                "w:t" => active.in_t = true,
                "w:delText" => active.in_del_t = true,
                "w:tab" => {
                    if active.run_depth > 0
                        && active.rpr_depth == 0
                        && active.p_stack.last().is_some_and(|p| p.ppr_depth == 0)
                    {
                        active.push_inline_char('\t');
                    }
                }
                "w:br" | "w:cr" => active.push_br_cr(),
                "w:noBreakHyphen" | "w:sym" => active.handle_inline_char_tag(qname, e),
                _ => {}
            }
        }
    }

    fn handle_empty(
        &mut self,
        qname: &str,
        e: &quick_xml::events::BytesStart<'_>,
        ev_start: usize,
        ev_end: usize,
        ac_stack: &mut [ActiveAlternateContent],
        textboxes: &mut Vec<TextboxSpan>,
    ) {
        if qname == "v:textbox" {
            self.pending_v_textbox = None;
            self.last_matched_tb_idx = None;
            return;
        }
        if qname == "w:txbxContent" {
            let vml_meta = self.vml_stack.last();
            let tb_span = self.pending_v_textbox.take().map(|s| ByteSpan {
                start: s,
                end: ev_end,
            });
            let idx = attach_fallback_textbox_content(
                Vec::new(),
                Vec::new(),
                ByteSpan {
                    start: ev_start,
                    end: ev_end,
                },
                tb_span,
                vml_meta,
                ac_stack,
                textboxes,
            );
            self.last_matched_tb_idx = Some(idx);
            return;
        }
        if let Some(active) = self.stack.last_mut() {
            match qname {
                "w:p" => {
                    let span = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    active.para_spans.push(span);
                    active.paragraphs.push(TextboxParagraphSpan {
                        local_index: active.paragraphs.len(),
                        para_idx: None,
                        span,
                        text: String::new(),
                        original_text: String::new(),
                        final_text: String::new(),
                    });
                }
                "w:br" | "w:cr" => active.push_br_cr(),
                "w:tab" => {
                    if active.run_depth > 0
                        && active.rpr_depth == 0
                        && active.p_stack.last().is_some_and(|p| p.ppr_depth == 0)
                    {
                        active.push_inline_char('\t');
                    }
                }
                "w:noBreakHyphen" | "w:sym" => active.handle_inline_char_tag(qname, e),
                _ => {}
            }
        }
    }

    fn handle_text(&mut self, txt: &str) {
        let Some(active) = self.stack.last_mut() else {
            return;
        };
        let Some(p) = active.p_stack.last_mut() else {
            return;
        };
        if active.in_del_t {
            p.original_text.push_str(txt);
        } else if active.in_t {
            if active.del_depth == 0 {
                p.plain_text.push_str(txt);
                p.final_text.push_str(txt);
            }
            if active.ins_depth == 0 {
                p.original_text.push_str(txt);
            }
        }
    }

    fn handle_end(
        &mut self,
        qname: &str,
        ev_end: usize,
        ac_stack: &mut [ActiveAlternateContent],
        textboxes: &mut Vec<TextboxSpan>,
    ) {
        if is_vml_shape_tag(qname) {
            self.vml_stack.pop();
            self.last_matched_tb_idx = None;
            return;
        }
        if qname == "v:textbox" {
            if let Some(tb_idx) = self.last_matched_tb_idx.take() {
                if let Some(tb) = textboxes.get_mut(tb_idx) {
                    if let Some(existing) = tb.fallback_textbox_span {
                        tb.fallback_textbox_span = Some(ByteSpan {
                            start: existing.start,
                            end: ev_end,
                        });
                    }
                }
            }
            self.pending_v_textbox = None;
            return;
        }
        if qname == "w:txbxContent" {
            if let Some(mut done) = self.stack.pop() {
                done.paragraphs.sort_by_key(|p| p.span.start);
                for (i, p) in done.paragraphs.iter_mut().enumerate() {
                    p.local_index = i;
                }
                done.para_spans.sort_by_key(|s| s.start);
                let tb_span = done.textbox_start.map(|s| ByteSpan {
                    start: s,
                    end: ev_end,
                });
                let vml_meta = self.vml_stack.last();
                let idx = attach_fallback_textbox_content(
                    done.paragraphs,
                    done.para_spans,
                    ByteSpan {
                        start: done.content_start,
                        end: ev_end,
                    },
                    tb_span,
                    vml_meta,
                    ac_stack,
                    textboxes,
                );
                self.last_matched_tb_idx = Some(idx);
            }
            return;
        }
        if let Some(active) = self.stack.last_mut() {
            match qname {
                "w:t" => active.in_t = false,
                "w:delText" => active.in_del_t = false,
                "w:pPr" => {
                    if let Some(p) = active.p_stack.last_mut() {
                        p.ppr_depth = p.ppr_depth.saturating_sub(1);
                    }
                }
                "w:r" => active.run_depth = active.run_depth.saturating_sub(1),
                "w:rPr" => active.rpr_depth = active.rpr_depth.saturating_sub(1),
                "w:ins" | "w:moveTo" => active.ins_depth = active.ins_depth.saturating_sub(1),
                "w:del" | "w:moveFrom" => active.del_depth = active.del_depth.saturating_sub(1),
                "w:p" => {
                    if let Some(p) = active.p_stack.pop() {
                        let span = ByteSpan {
                            start: p.start,
                            end: ev_end,
                        };
                        active.para_spans.push(span);
                        active.paragraphs.push(TextboxParagraphSpan {
                            local_index: active.paragraphs.len(),
                            para_idx: None,
                            span,
                            text: p.plain_text,
                            original_text: p.original_text,
                            final_text: p.final_text,
                        });
                    }
                }
                _ => {}
            }
        }
    }
}

fn extract_vml_shape_meta(e: &quick_xml::events::BytesStart<'_>) -> ShapeMeta {
    let mut id = None;
    let mut title = None;
    let mut alt = None;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            "id" => {
                let v = decode_attr_lossy(&attr);
                if !v.is_empty() {
                    id = Some(v);
                }
            }
            "o:title" => {
                let v = decode_attr_lossy(&attr);
                if !v.is_empty() {
                    title = Some(v);
                }
            }
            "alt" => {
                let v = decode_attr_lossy(&attr);
                if !v.is_empty() {
                    alt = Some(v);
                }
            }
            _ => {}
        }
    }
    ShapeMeta {
        id,
        name: title.or(alt),
    }
}

fn merge_shape_meta(
    meta: &mut ShapeMeta,
    e: &quick_xml::events::BytesStart<'_>,
    prefer_existing_nonzero: bool,
) {
    let mut cand_id = None;
    let mut cand_name = None;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            "id" | "w:id" => {
                let v = decode_attr_lossy(&attr);
                if !v.is_empty() {
                    cand_id = Some(v);
                }
            }
            "name" => {
                let v = decode_attr_lossy(&attr);
                if !v.is_empty() {
                    cand_name = Some(v);
                }
            }
            _ => {}
        }
    }
    if let Some(id) = cand_id {
        let should_replace = match &meta.id {
            None => true,
            Some(_) if prefer_existing_nonzero && id == "0" => false,
            Some(prev) => prev == "0" && id != "0",
        };
        if should_replace {
            meta.id = Some(id);
        }
    }
    if let Some(name) = cand_name {
        if meta.name.is_none() {
            meta.name = Some(name);
        }
    }
}

fn attach_fallback_textbox_content(
    fb_paragraphs: Vec<TextboxParagraphSpan>,
    fb_para_spans: Vec<ByteSpan>,
    content_span: ByteSpan,
    textbox_span: Option<ByteSpan>,
    vml_meta: Option<&ShapeMeta>,
    ac_stack: &mut [ActiveAlternateContent],
    textboxes: &mut Vec<TextboxSpan>,
) -> usize {
    let fb_text = fb_paragraphs
        .iter()
        .map(|p| p.final_text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    if let Some(ac) = ac_stack.last_mut() {
        if let Some(&tb_idx) = ac.textbox_indices.get(ac.fallback_matched_count) {
            ac.fallback_matched_count += 1;
            let tb = &mut textboxes[tb_idx];
            tb.fallback_content_span = Some(content_span);
            if textbox_span.is_some() {
                tb.fallback_textbox_span = textbox_span;
            }
            tb.fallback_para_spans = fb_para_spans;
            tb.fallback_text = Some(fb_text);
            if tb.textbox_id.is_none() {
                tb.textbox_id = vml_meta.and_then(|m| m.id.clone());
            }
            if tb.name.is_none() {
                tb.name = vml_meta.and_then(|m| m.name.clone());
            }
            return tb_idx;
        }
        let tb_idx = textboxes.len();
        textboxes.push(TextboxSpan {
            index: tb_idx,
            textbox_id: vml_meta.and_then(|m| m.id.clone()),
            name: vml_meta.and_then(|m| m.name.clone()),
            alternate_content_span: None,
            choice_txbx_span: None,
            choice_content_span: None,
            fallback_textbox_span: textbox_span,
            fallback_content_span: Some(content_span),
            paragraphs: fb_paragraphs,
            text: fb_text.clone(),
            fallback_para_spans: fb_para_spans,
            fallback_text: Some(fb_text),
            host_para_idx: ac.host_para_idx,
        });
        ac.textbox_indices.push(tb_idx);
        ac.fallback_matched_count += 1;
        return tb_idx;
    }

    let tb_idx = textboxes.len();
    textboxes.push(TextboxSpan {
        index: tb_idx,
        textbox_id: vml_meta.and_then(|m| m.id.clone()),
        name: vml_meta.and_then(|m| m.name.clone()),
        alternate_content_span: None,
        choice_txbx_span: None,
        choice_content_span: None,
        fallback_textbox_span: textbox_span,
        fallback_content_span: Some(content_span),
        paragraphs: fb_paragraphs,
        text: fb_text.clone(),
        fallback_para_spans: fb_para_spans,
        fallback_text: Some(fb_text),
        host_para_idx: None,
    });
    tb_idx
}

#[inline]
pub(crate) fn is_root_part_tag(qname: &str) -> bool {
    matches!(
        qname,
        "w:document" | "w:hdr" | "w:ftr" | "w:footnotes" | "w:endnotes" | "w:comments"
    )
}

#[inline]
pub(crate) fn is_citation_tag_val(val: &str) -> bool {
    let upper = val.to_ascii_uppercase();
    upper.contains("MENDELEY") || upper.contains("ZOTERO") || upper.contains("CITATION")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FldCharKind {
    Begin,
    Separate,
    End,
}

#[inline]
pub(crate) fn parse_fld_char_kind(e: &quick_xml::events::BytesStart<'_>) -> Option<FldCharKind> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:fldCharType" {
            return match decode_attr_lossy(&attr).as_str() {
                "begin" => Some(FldCharKind::Begin),
                "separate" => Some(FldCharKind::Separate),
                "end" => Some(FldCharKind::End),
                _ => None,
            };
        }
    }
    None
}

#[inline]
pub(crate) fn decode_text_event<'a>(
    event: &'a Event<'a>,
    ev_start: usize,
) -> Result<Option<std::borrow::Cow<'a, str>>, SpanError> {
    match event {
        Event::Text(e) => Ok(Some(e.xml10_content())),
        Event::CData(e) => Ok(Some(std::borrow::Cow::Borrowed(e.as_ref()))),
        Event::GeneralRef(e) => {
            crate::decode_general_ref(e)
                .map(Some)
                .map_err(|err| SpanError::XmlParse {
                    offset: ev_start,
                    detail: err.to_string(),
                })
        }
        _ => Ok(None),
    }
}

/// Decodes an OOXML `<w:sym w:font="..." w:char="..."/>` element into a standard Unicode scalar.
///
/// Handles `"Symbol"` (case-insensitive) and Word Symbol PUA codepoints `0xF020..=0xF0FF`
/// by mapping the Adobe Symbol encoding byte (`cp & 0xFF`) to Greek letters, mathematical
/// operators, arrows, and typography symbols, and passes through valid non-PUA Unicode.
pub fn decode_w_sym(font: Option<&str>, char_hex: Option<&str>) -> Option<char> {
    let raw = char_hex?.trim();
    let hex = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    if hex.is_empty() {
        return None;
    }
    let cp = u32::from_str_radix(hex, 16).ok()?;
    let is_symbol_font = font
        .map(|f| f.trim().eq_ignore_ascii_case("Symbol"))
        .unwrap_or(false);
    if is_symbol_font || (0xF020..=0xF0FF).contains(&cp) {
        let byte = (cp & 0xFF) as u8;
        return match byte {
            0x41 => Some('Α'),
            0x42 => Some('Β'),
            0x43 => Some('Χ'),
            0x44 => Some('Δ'),
            0x45 => Some('Ε'),
            0x46 => Some('Φ'),
            0x47 => Some('Γ'),
            0x48 => Some('Η'),
            0x49 => Some('Ι'),
            0x4A => Some('ϑ'),
            0x4B => Some('Κ'),
            0x4C => Some('Λ'),
            0x4D => Some('Μ'),
            0x4E => Some('Ν'),
            0x4F => Some('Ο'),
            0x50 => Some('Π'),
            0x51 => Some('Θ'),
            0x52 => Some('Ρ'),
            0x53 => Some('Σ'),
            0x54 => Some('Τ'),
            0x55 => Some('Υ'),
            0x56 => Some('ς'),
            0x57 => Some('Ω'),
            0x58 => Some('Ξ'),
            0x59 => Some('Ψ'),
            0x5A => Some('Ζ'),
            0x61 => Some('α'),
            0x62 => Some('β'),
            0x63 => Some('χ'),
            0x64 => Some('δ'),
            0x65 => Some('ε'),
            0x66 => Some('φ'),
            0x67 => Some('γ'),
            0x68 => Some('η'),
            0x69 => Some('ι'),
            0x6A => Some('ϕ'),
            0x6B => Some('κ'),
            0x6C => Some('λ'),
            0x6D => Some('μ'),
            0x6E => Some('ν'),
            0x6F => Some('ο'),
            0x70 => Some('π'),
            0x71 => Some('θ'),
            0x72 => Some('ρ'),
            0x73 => Some('σ'),
            0x74 => Some('τ'),
            0x75 => Some('υ'),
            0x76 => Some('ϖ'),
            0x77 => Some('ω'),
            0x78 => Some('ξ'),
            0x79 => Some('ψ'),
            0x7A => Some('ζ'),
            0x20 => Some(' '),
            0x22 => Some('∀'),
            0x24 => Some('∃'),
            0x27 => Some('∋'),
            0x2A => Some('∗'),
            0x2D => Some('−'),
            0x40 => Some('≅'),
            0x5C => Some('∴'),
            0x5E => Some('⊥'),
            0x7E => Some('∼'),
            0xA0 => Some('€'),
            0xA1 => Some('ϒ'),
            0xA2 => Some('′'),
            0xA3 => Some('≤'),
            0xA4 => Some('⁄'),
            0xA5 => Some('∞'),
            0xA6 => Some('ƒ'),
            0xA7 => Some('♣'),
            0xA8 => Some('♦'),
            0xA9 => Some('♥'),
            0xAA => Some('♠'),
            0xAB => Some('↔'),
            0xAC => Some('←'),
            0xAD => Some('↑'),
            0xAE => Some('→'),
            0xAF => Some('↓'),
            0xB0 => Some('°'),
            0xB1 => Some('±'),
            0xB2 => Some('″'),
            0xB3 => Some('≥'),
            0xB4 => Some('×'),
            0xB5 => Some('∝'),
            0xB6 => Some('∂'),
            0xB7 => Some('•'),
            0xB8 => Some('÷'),
            0xB9 => Some('≠'),
            0xBA => Some('≡'),
            0xBB => Some('≈'),
            0xBC => Some('…'),
            0xC0 => Some('ℵ'),
            0xC4 => Some('⊗'),
            0xC5 => Some('⊕'),
            0xC6 => Some('∅'),
            0xC7 => Some('∩'),
            0xC8 => Some('∪'),
            0xC9 => Some('⊃'),
            0xCA => Some('⊇'),
            0xCB => Some('⊄'),
            0xCC => Some('⊂'),
            0xCD => Some('⊆'),
            0xCE => Some('∈'),
            0xCF => Some('∉'),
            0xD0 => Some('∠'),
            0xD1 => Some('∇'),
            0xD5 => Some('∏'),
            0xD6 => Some('√'),
            0xD7 => Some('·'),
            0xD8 => Some('¬'),
            0xD9 => Some('∧'),
            0xDA => Some('∨'),
            0xDB => Some('⇔'),
            0xDC => Some('⇐'),
            0xDD => Some('⇑'),
            0xDE => Some('⇒'),
            0xDF => Some('⇓'),
            0xE0 => Some('◊'),
            0xE5 => Some('∑'),
            0xF2 => Some('∫'),
            0x21..=0x7F => char::from_u32(byte as u32),
            _ => None,
        };
    }
    if !(0xE000..=0xF8FF).contains(&cp) && cp >= 0x20 && !(0x7F..=0x9F).contains(&cp) {
        char::from_u32(cp)
    } else {
        None
    }
}

/// Extracts `w:font` / `w:char` attributes from a `<w:sym>` XML element and decodes it via [`decode_w_sym`].
pub fn decode_w_sym_elem(e: &quick_xml::events::BytesStart<'_>) -> Option<char> {
    let mut font = None;
    let mut ch = None;
    for attr in e.attributes().flatten() {
        match attr.key.local_name().as_ref() {
            "font" => font = Some(decode_attr_lossy(&attr)),
            "char" => ch = Some(decode_attr_lossy(&attr)),
            _ => {}
        }
    }
    decode_w_sym(font.as_deref(), ch.as_deref())
}

fn extract_fld_simple_instr(e: &quick_xml::events::BytesStart<'_>) -> String {
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        if k == "w:instr" || k == "instr" {
            return decode_attr_lossy(&attr);
        }
    }
    String::new()
}

fn push_unique(vec: &mut Vec<String>, val: String) {
    if !val.is_empty() && !vec.iter().any(|existing| existing == &val) {
        vec.push(val);
    }
}

fn extract_w_id(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:id" {
            let v = decode_attr_lossy(&attr);
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

fn is_on_off_enabled(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val" {
            let decoded = decode_attr_lossy(&attr);
            let v = decoded.trim();
            return !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"));
        }
    }
    true
}

fn record_revision_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    seen_rev_ids: &mut std::collections::HashSet<String>,
    stats: &mut RevisionStats,
) -> Option<String> {
    let mut rev_id = None;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            "w:id" => {
                let id_str = decode_attr_lossy(&attr);
                if let Ok(id_num) = id_str.parse::<u64>() {
                    stats.max_id = stats.max_id.max(id_num);
                }
                if !id_str.is_empty() && !seen_rev_ids.insert(id_str.clone()) {
                    push_unique(&mut stats.duplicate_rev_ids, id_str.clone());
                }
                rev_id = Some(id_str);
            }
            "w:author" => {
                push_unique(&mut stats.authors, decode_attr_lossy(&attr));
            }
            _ => {}
        }
    }
    rev_id
}

#[derive(Default)]
struct RevisionTracker {
    stats: RevisionStats,
    seen_ids: std::collections::HashSet<String>,
    open_move_from_ranges: std::collections::HashSet<String>,
    open_move_to_ranges: std::collections::HashSet<String>,
    ins_depth: usize,
    del_depth: usize,
    pr_change_depth: usize,
}

impl RevisionTracker {
    #[inline]
    fn in_revision(&self) -> bool {
        self.ins_depth > 0 || self.del_depth > 0
    }

    #[inline]
    fn handle_tag(
        &mut self,
        qname: &str,
        e: &quick_xml::events::BytesStart<'_>,
        is_start: bool,
        rpr_depth: usize,
        in_run: bool,
        p_stack: &mut [ActivePara],
    ) -> bool {
        match qname {
            "w:ins" => {
                if is_start {
                    self.ins_depth += 1;
                }
                self.stats.ins_count += 1;
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                if let Some(p) = p_stack.last_mut() {
                    p.has_revisions = true;
                }
                true
            }
            "w:del" => {
                if is_start {
                    self.del_depth += 1;
                }
                self.stats.del_count += 1;
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                if let Some(p) = p_stack.last_mut() {
                    p.has_revisions = true;
                }
                true
            }
            "w:moveFrom" => {
                if is_start {
                    self.del_depth += 1;
                }
                self.stats.move_from_count += 1;
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                if let Some(p) = p_stack.last_mut() {
                    p.has_revisions = true;
                }
                true
            }
            "w:moveTo" => {
                if is_start {
                    self.ins_depth += 1;
                }
                self.stats.move_to_count += 1;
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                if let Some(p) = p_stack.last_mut() {
                    p.has_revisions = true;
                }
                true
            }
            "w:moveFromRangeStart" => {
                if let Some(id) = record_revision_attrs(e, &mut self.seen_ids, &mut self.stats) {
                    self.open_move_from_ranges.insert(id);
                }
                if let Some(p) = p_stack.last_mut() {
                    p.has_revisions = true;
                }
                true
            }
            "w:moveFromRangeEnd" => {
                if let Some(id) = extract_w_id(e) {
                    if !self.open_move_from_ranges.remove(&id) {
                        self.stats
                            .unpaired_move_markers
                            .push(format!("moveFromRangeEnd:{id}"));
                    }
                }
                true
            }
            "w:moveToRangeStart" => {
                if let Some(id) = record_revision_attrs(e, &mut self.seen_ids, &mut self.stats) {
                    self.open_move_to_ranges.insert(id);
                }
                if let Some(p) = p_stack.last_mut() {
                    p.has_revisions = true;
                }
                true
            }
            "w:moveToRangeEnd" => {
                if let Some(id) = extract_w_id(e) {
                    if !self.open_move_to_ranges.remove(&id) {
                        self.stats
                            .unpaired_move_markers
                            .push(format!("moveToRangeEnd:{id}"));
                    }
                }
                true
            }
            "w:tblGridChange" => {
                self.stats.tbl_grid_change_count += 1;
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                true
            }
            "w:rPrChange" | "w:pPrChange" => {
                if is_start {
                    self.pr_change_depth += 1;
                }
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                true
            }
            "w:sectPrChange" | "w:tblPrChange" | "w:tcPrChange" | "w:trPrChange" => {
                record_revision_attrs(e, &mut self.seen_ids, &mut self.stats);
                true
            }
            "w:vanish" | "w:webHidden" => {
                let in_ppr = p_stack.last().is_some_and(|p| p.ppr_depth > 0);
                if rpr_depth > 0
                    && in_run
                    && !in_ppr
                    && self.pr_change_depth == 0
                    && is_on_off_enabled(e)
                {
                    if let Some(p) = p_stack.last_mut() {
                        p.has_hidden_text = true;
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn finish(mut self) -> RevisionStats {
        for id in self.open_move_from_ranges {
            self.stats
                .unpaired_move_markers
                .push(format!("moveFromRangeStart:{id}"));
        }
        for id in self.open_move_to_ranges {
            self.stats
                .unpaired_move_markers
                .push(format!("moveToRangeStart:{id}"));
        }
        self.stats.unpaired_move_markers.sort();
        self.stats
    }
}

#[inline]
fn handle_bookmark_tag(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    ev_start: usize,
    ev_end: usize,
    p_stack: &[ActivePara],
    bookmarks: &mut Vec<BookmarkSpan>,
    open_bookmarks: &mut HashMap<String, Vec<usize>>,
) -> bool {
    match qname {
        "w:bookmarkStart" => {
            let mut bm_id = None;
            let mut bm_name = None;
            for attr in e.attributes().flatten() {
                match attr.key.as_ref() {
                    "w:id" => bm_id = Some(decode_attr_lossy(&attr)),
                    "w:name" => bm_name = Some(decode_attr_lossy(&attr)),
                    _ => {}
                }
            }
            if let (Some(id), Some(name)) = (bm_id, bm_name) {
                let bm_idx = bookmarks.len();
                open_bookmarks.entry(id.clone()).or_default().push(bm_idx);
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
            true
        }
        "w:bookmarkEnd" => {
            for attr in e.attributes().flatten() {
                if attr.key.as_ref() == "w:id" {
                    let id = decode_attr_lossy(&attr);
                    if let Some(bm_idx) = open_bookmarks.get_mut(&id).and_then(Vec::pop) {
                        if let Some(bm) = bookmarks.get_mut(bm_idx) {
                            bm.end_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                    }
                }
            }
            true
        }
        _ => false,
    }
}

#[inline]
fn is_in_field_instruction(field_stack: &[ActiveField], txbx_depth: usize) -> bool {
    field_stack
        .iter()
        .any(|f| f.txbx_depth == txbx_depth && f.separate_run_span.is_none())
}

#[inline]
fn min_valid_simple_field_complex_depth(field_stack: &[ActiveField], txbx_depth: usize) -> usize {
    let mut seen = 0usize;
    let mut min_depth = 0usize;
    for f in field_stack.iter().filter(|f| f.txbx_depth == txbx_depth) {
        seen += 1;
        if f.separate_run_span.is_none() {
            min_depth = seen;
        }
    }
    min_depth
}

#[inline]
fn push_doc_text(
    txt: &str,
    ins_depth: usize,
    del_depth: usize,
    txbx_depth: usize,
    p_stack: &mut [ActivePara],
    field_stack: &mut [ActiveField],
    simple_field_stack: &mut [ActiveSimpleField],
) {
    let in_field_instr = is_in_field_instruction(field_stack, txbx_depth);
    if !in_field_instr {
        if let Some(p) = p_stack.last_mut() {
            if del_depth == 0 {
                p.plain_text.push_str(txt);
                p.final_text.push_str(txt);
            }
            if ins_depth == 0 {
                p.original_text.push_str(txt);
            }
        }
    }
    if del_depth == 0 {
        for active_f in field_stack.iter_mut().rev() {
            if active_f.txbx_depth != txbx_depth || active_f.separate_run_span.is_none() {
                break;
            }
            active_f.display_text.push_str(txt);
        }
        let min_complex = min_valid_simple_field_complex_depth(field_stack, txbx_depth);
        for active_sf in simple_field_stack.iter_mut().rev() {
            if active_sf.txbx_depth != txbx_depth || active_sf.complex_depth < min_complex {
                break;
            }
            active_sf.display_text.push_str(txt);
        }
    }
}

#[inline]
fn push_doc_inline_char(
    ch: char,
    ins_depth: usize,
    del_depth: usize,
    txbx_depth: usize,
    p_stack: &mut [ActivePara],
    field_stack: &mut [ActiveField],
    simple_field_stack: &mut [ActiveSimpleField],
) {
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    push_doc_text(
        s,
        ins_depth,
        del_depth,
        txbx_depth,
        p_stack,
        field_stack,
        simple_field_stack,
    );
}

#[inline]
fn handle_doc_inline_char_tag(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    ins_depth: usize,
    del_depth: usize,
    txbx_depth: usize,
    p_stack: &mut [ActivePara],
    field_stack: &mut [ActiveField],
    simple_field_stack: &mut [ActiveSimpleField],
) -> bool {
    match qname {
        "w:noBreakHyphen" => {
            push_doc_inline_char(
                '\u{2011}',
                ins_depth,
                del_depth,
                txbx_depth,
                p_stack,
                field_stack,
                simple_field_stack,
            );
            true
        }
        "w:sym" => {
            if let Some(ch) = decode_w_sym_elem(e) {
                push_doc_inline_char(
                    ch,
                    ins_depth,
                    del_depth,
                    txbx_depth,
                    p_stack,
                    field_stack,
                    simple_field_stack,
                );
            }
            true
        }
        _ => false,
    }
}

#[inline]
fn record_root_open_tag(
    e: &quick_xml::events::BytesStart<'_>,
    ev_start: usize,
    ev_end: usize,
    root_open_tag_span: &mut ByteSpan,
    namespaces: &mut Vec<(String, String)>,
    mc_ignorable: &mut Vec<String>,
) {
    *root_open_tag_span = ByteSpan {
        start: ev_start,
        end: ev_end,
    };
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        let v = decode_attr_lossy(&attr);
        if let Some(prefix) = k.strip_prefix("xmlns:") {
            namespaces.push((prefix.to_string(), v));
        } else if k == "xmlns" {
            namespaces.push((String::new(), v));
        } else if k == "mc:Ignorable" {
            *mc_ignorable = v.split_whitespace().map(|s| s.to_string()).collect();
        }
    }
}

#[inline]
fn handle_p_style_tag(e: &quick_xml::events::BytesStart<'_>, p_stack: &mut [ActivePara]) {
    if let Some(p) = p_stack.last_mut() {
        if p.ppr_depth == 1 && p.style.is_none() {
            for attr in e.attributes().flatten() {
                if attr.key.as_ref() == "w:val" {
                    p.style = Some(decode_attr_lossy(&attr));
                }
            }
        }
    }
}

#[inline]
fn handle_sdt_tag_elem(e: &quick_xml::events::BytesStart<'_>, sdt_stack: &mut [ActiveSdt]) {
    if let Some(sdt) = sdt_stack.last_mut() {
        if sdt.sdt_pr_depth > 0 {
            for attr in e.attributes().flatten() {
                if attr.key.as_ref() == "w:val" && is_citation_tag_val(&decode_attr_lossy(&attr)) {
                    sdt.is_citation = true;
                }
            }
        }
    }
}

#[inline]
fn handle_comment_marker_elem(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    p_stack: &mut [ActivePara],
    comment_refs: &mut Vec<CommentRef>,
) {
    if let Some(p) = p_stack.last_mut() {
        p.has_comments = true;
    }
    if qname == "w:commentReference" {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref() == "w:id" {
                comment_refs.push(CommentRef {
                    id: decode_attr_lossy(&attr),
                    para_idx: p_stack.last().map(|p| p.index),
                });
            }
        }
    }
}

#[inline]
fn handle_doc_br_cr(
    in_del_text: bool,
    del_depth: usize,
    ins_depth: usize,
    txbx_depth: usize,
    p_stack: &mut [ActivePara],
    field_stack: &[ActiveField],
) {
    if is_in_field_instruction(field_stack, txbx_depth) {
        return;
    }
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

struct FieldParseState {
    fields: Vec<FieldSpan>,
    orphan_fld_chars: Vec<OrphanFldChar>,
    field_stack: Vec<ActiveField>,
    simple_field_stack: Vec<ActiveSimpleField>,
    next_field_idx: usize,
}

impl FieldParseState {
    fn new() -> Self {
        Self {
            fields: Vec::new(),
            orphan_fld_chars: Vec::new(),
            field_stack: Vec::new(),
            simple_field_stack: Vec::new(),
            next_field_idx: 0,
        }
    }

    fn handle_fld_char(
        &mut self,
        e: &quick_xml::events::BytesStart<'_>,
        ev_span: ByteSpan,
        is_start: bool,
        txbx_depth: usize,
        in_revision: bool,
        del_depth: usize,
        p_stack: &mut [ActivePara],
        run_stack: &mut [ActiveRun],
    ) {
        if let Some(r) = run_stack.last_mut() {
            r.open_begin_field_idx = None;
        }
        let Some(kind) = parse_fld_char_kind(e) else {
            return;
        };
        let run_start = run_stack.last().map_or(ev_span.start, |r| r.start);
        let tentative_span = ByteSpan {
            start: run_start,
            end: ev_span.end,
        };
        let para_idx = p_stack.last().map(|p| p.index);

        match kind {
            FldCharKind::Begin => {
                if let Some(p) = p_stack.last_mut() {
                    p.has_citations = true;
                }
                let idx = self.next_field_idx;
                self.next_field_idx += 1;
                self.field_stack.push(ActiveField {
                    index: idx,
                    begin_run_span: tentative_span,
                    separate_run_span: None,
                    para_idx,
                    instr_text: String::new(),
                    display_text: String::new(),
                    fld_data: None,
                    in_revision,
                    begin_del_depth: del_depth,
                    txbx_depth,
                });
                if let Some(r) = run_stack.last_mut() {
                    r.fld_data = None;
                    r.begin_field_indices.push(idx);
                    r.open_begin_field_idx = is_start.then_some(idx);
                }
            }
            FldCharKind::Separate => {
                if let Some(active_f) = self
                    .field_stack
                    .iter_mut()
                    .rev()
                    .find(|f| f.txbx_depth == txbx_depth)
                {
                    if active_f.separate_run_span.is_some() {
                        let pos = self.orphan_fld_chars.len();
                        self.orphan_fld_chars.push(OrphanFldChar {
                            kind: "duplicate_separate".to_string(),
                            fld_char_type: "separate".to_string(),
                            run_span: tentative_span,
                            para_idx,
                        });
                        if let Some(r) = run_stack.last_mut() {
                            r.orphan_indices.push(pos);
                        }
                    } else {
                        active_f.separate_run_span = Some(tentative_span);
                        if let Some(r) = run_stack.last_mut() {
                            r.sep_field_indices.push(active_f.index);
                        }
                    }
                } else {
                    let pos = self.orphan_fld_chars.len();
                    self.orphan_fld_chars.push(OrphanFldChar {
                        kind: "stray_separate".to_string(),
                        fld_char_type: "separate".to_string(),
                        run_span: tentative_span,
                        para_idx,
                    });
                    if let Some(r) = run_stack.last_mut() {
                        r.orphan_indices.push(pos);
                    }
                }
            }
            FldCharKind::End => {
                if let Some(pos) = self
                    .field_stack
                    .iter()
                    .rposition(|f| f.txbx_depth == txbx_depth)
                {
                    let active_f = self.field_stack.remove(pos);
                    self.fields.push(FieldSpan {
                        index: active_f.index,
                        begin_run_span: active_f.begin_run_span,
                        separate_run_span: active_f.separate_run_span,
                        end_run_span: Some(tentative_span),
                        full_span: ByteSpan {
                            start: active_f.begin_run_span.start,
                            end: tentative_span.end,
                        },
                        para_idx: active_f.para_idx,
                        end_para_idx: para_idx,
                        instr_text: active_f.instr_text,
                        display_text: active_f.display_text,
                        fld_data: active_f.fld_data,
                        balanced: true,
                        in_revision: active_f.in_revision,
                    });
                    if let Some(r) = run_stack.last_mut() {
                        r.end_field_indices.push(active_f.index);
                    }
                } else {
                    let pos = self.orphan_fld_chars.len();
                    self.orphan_fld_chars.push(OrphanFldChar {
                        kind: "unmatched_end".to_string(),
                        fld_char_type: "end".to_string(),
                        run_span: tentative_span,
                        para_idx,
                    });
                    if let Some(r) = run_stack.last_mut() {
                        r.orphan_indices.push(pos);
                    }
                }
            }
        }
    }

    fn attach_fld_data(&mut self, raw: &str, target_idx: Option<usize>) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(id) = target_idx else {
            return;
        };
        if let Some(active_f) = self.field_stack.iter_mut().rev().find(|f| f.index == id) {
            active_f.fld_data = Some(trimmed.to_string());
        } else if let Some(done_f) = self.fields.iter_mut().rev().find(|f| f.index == id) {
            done_f.fld_data = Some(trimmed.to_string());
        }
    }

    fn finalize_run_spans(&mut self, run: ActiveRun, run_span: ByteSpan) {
        for idx in run.begin_field_indices {
            if let Some(af) = self.field_stack.iter_mut().rev().find(|f| f.index == idx) {
                af.begin_run_span = run_span;
            } else if let Some(f) = self.fields.iter_mut().rev().find(|f| f.index == idx) {
                f.begin_run_span = run_span;
                f.full_span.start = run_span.start;
            }
        }
        for idx in run.sep_field_indices {
            if let Some(af) = self.field_stack.iter_mut().rev().find(|f| f.index == idx) {
                af.separate_run_span = Some(run_span);
            } else if let Some(f) = self.fields.iter_mut().rev().find(|f| f.index == idx) {
                f.separate_run_span = Some(run_span);
            }
        }
        for idx in run.end_field_indices {
            if let Some(f) = self.fields.iter_mut().rev().find(|f| f.index == idx) {
                f.end_run_span = Some(run_span);
                f.full_span.end = run_span.end;
            }
        }
        for pos in run.orphan_indices {
            if let Some(orphan) = self.orphan_fld_chars.get_mut(pos) {
                orphan.run_span = run_span;
            }
        }
    }
}

impl DocumentIndex {
    /// Returns the precomputed incoming complex field separator stack (`begin`..`end`)
    /// active at the opening `<w:p>` tag at `para_start`.
    ///
    /// Returns `&[]` in `O(1)` when no cross-paragraph complex fields exist, and
    /// performs an `O(log K)` binary search over the sparse table otherwise.
    #[inline]
    pub fn incoming_complex_fields(&self, para_start: usize) -> &[bool] {
        if self.incoming_complex_fields.is_empty() {
            return &[];
        }
        match self
            .incoming_complex_fields
            .binary_search_by_key(&para_start, |&(start, _)| start)
        {
            Ok(idx) => self
                .incoming_complex_fields
                .get(idx)
                .map_or(&[], |(_, stack)| stack.as_slice()),
            Err(_) => &[],
        }
    }

    /// Parses `word/document.xml` in a single zero-copy forward pass and records
    /// exact UTF-8 byte intervals without modifying or re-serializing anything.
    pub fn parse(xml: &str) -> Result<Self, SpanError> {
        Self::parse_impl::<false>(xml, false).map(|(idx, _)| idx)
    }

    /// Parses an OOXML story part in a single forward pass while enforcing full XML
    /// well-formedness and lexical namespace-scope checks (`XmlWellFormedChecker`).
    ///
    /// When `collect_hyperlink_rids` is `true`, also collects `r:id` values from top-level
    /// `<w:hyperlink>` elements outside `<mc:Fallback>`, matching `list_hyperlinks`.
    pub fn parse_strict(
        xml: &str,
        collect_hyperlink_rids: bool,
    ) -> Result<(Self, Vec<String>), SpanError> {
        Self::parse_impl::<true>(xml, collect_hyperlink_rids)
    }

    fn parse_impl<const STRICT: bool>(
        xml: &str,
        collect_hyperlink_rids: bool,
    ) -> Result<(Self, Vec<String>), SpanError> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);
        let mut wf_checker = if STRICT {
            Some(crate::patch::XmlWellFormedChecker::new())
        } else {
            None
        };
        let mut hyperlink_r_ids = Vec::new();
        let mut hyperlink_depth = 0usize;

        let mut root_open_tag_span = ByteSpan { start: 0, end: 0 };
        let mut found_root = false;
        let mut namespaces = Vec::new();
        let mut mc_ignorable = Vec::new();

        let mut paragraphs = Vec::new();
        let mut tables = Vec::new();
        let mut field_state = FieldParseState::new();
        let mut simple_fields_count = 0usize;
        let mut sdt_citation_spans = Vec::new();
        let mut math_spans = Vec::new();
        let mut rev_tracker = RevisionTracker::default();
        let mut comment_refs = Vec::new();
        let mut bookmarks: Vec<BookmarkSpan> = Vec::new();
        let mut open_bookmarks: HashMap<String, Vec<usize>> = HashMap::new();
        let mut drawing_count = 0usize;
        let mut textboxes: Vec<TextboxSpan> = Vec::new();
        let mut incoming_complex_fields: Vec<(usize, Vec<bool>)> = Vec::new();
        let mut cf_tracker = crate::segments::ComplexFieldScopeTracker::new();

        let mut p_stack: Vec<ActivePara> = Vec::new();
        let mut tbl_stack: Vec<ActiveTable> = Vec::new();
        let mut math_stack: Vec<ActiveMath> = Vec::new();
        let mut sdt_stack: Vec<ActiveSdt> = Vec::new();
        let mut ac_stack: Vec<ActiveAlternateContent> = Vec::new();
        let mut drawing_meta_stack: Vec<ShapeMeta> = Vec::new();
        let mut vml_choice_stack: Vec<ShapeMeta> = Vec::new();
        let mut choice_txbx_stack: Vec<ActiveChoiceTextbox> = Vec::new();
        let mut pending_wps_txbx: Option<(usize, Option<String>)> = None;
        let mut pending_v_textbox_choice: Option<usize> = None;
        let mut last_choice_tb_idx: Option<usize> = None;
        let mut fb_tracker = FallbackTextboxTracker::default();
        let mut next_para_idx = 0usize;
        let mut next_table_idx = 0usize;
        let mut next_math_idx = 0usize;

        let mut run_stack: Vec<ActiveRun> = Vec::new();
        let mut txbx_depth = 0usize;
        let mut fallback_depth = 0usize;
        let mut rpr_depth = 0usize;
        let mut in_text = false;
        let mut in_del_text = false;
        let mut in_instr_text = false;
        let mut in_fld_data = false;
        let mut in_math_text = false;

        loop {
            let ev_start = reader.buffer_position() as usize;
            let event = reader.read_event().map_err(|e| SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
            let ev_end = reader.buffer_position() as usize;

            match event {
                Event::Eof => {
                    if STRICT && let Some(ref checker) = wf_checker {
                        checker.finish(ev_start)?;
                    }
                    break;
                }
                ref ev => {
                    if STRICT && let Some(ref mut checker) = wf_checker {
                        checker.check_event(xml, ev_start, ev)?;
                    }
                }
            }

            match event {
                Event::Eof => break,
                Event::Start(ref e) => {
                    let qn = e.name();
                    let qname = qn.as_ref();

                    if qname == "mc:Fallback" {
                        fallback_depth += 1;
                        if fallback_depth == 1 {
                            if let Some(ac) = ac_stack.last_mut() {
                                ac.in_fallback = true;
                            }
                        }
                        continue;
                    }
                    if fallback_depth > 0 {
                        fb_tracker.handle_start(qname, e, ev_start);
                        continue;
                    }

                    cf_tracker.handle_start(qname, e);

                    if !found_root && is_root_part_tag(qname) {
                        found_root = true;
                        record_root_open_tag(
                            e,
                            ev_start,
                            ev_end,
                            &mut root_open_tag_span,
                            &mut namespaces,
                            &mut mc_ignorable,
                        );
                    }

                    match qname {
                        "mc:AlternateContent" => {
                            ac_stack.push(ActiveAlternateContent {
                                start: ev_start,
                                host_para_idx: p_stack.last().map(|p| p.index),
                                in_fallback: false,
                                textbox_indices: Vec::new(),
                                fallback_matched_count: 0,
                            });
                        }
                        "w:hyperlink" if STRICT && collect_hyperlink_rids => {
                            if hyperlink_depth == 0 {
                                for attr in e.attributes().flatten() {
                                    if attr.key.as_ref() == "r:id" {
                                        let v = crate::decode_attr_lossy(&attr);
                                        if !v.trim().is_empty() {
                                            hyperlink_r_ids.push(v);
                                        }
                                        break;
                                    }
                                }
                            }
                            hyperlink_depth += 1;
                        }
                        "wps:txbx" => {
                            let wps_id = e.attributes().flatten().find_map(|a| {
                                if matches!(a.key.as_ref(), "id" | "w:id") {
                                    let v = decode_attr_lossy(&a);
                                    if v.is_empty() { None } else { Some(v) }
                                } else {
                                    None
                                }
                            });
                            pending_wps_txbx = Some((ev_start, wps_id));
                            last_choice_tb_idx = None;
                        }
                        "v:textbox" => {
                            pending_v_textbox_choice = Some(ev_start);
                            last_choice_tb_idx = None;
                        }
                        _ if is_vml_shape_tag(qname) => {
                            vml_choice_stack.push(extract_vml_shape_meta(e));
                        }
                        "wp:docPr" => {
                            if let Some(meta) = drawing_meta_stack.last_mut() {
                                merge_shape_meta(meta, e, false);
                            }
                        }
                        "wps:cNvPr" => {
                            if let Some(meta) = drawing_meta_stack.last_mut() {
                                merge_shape_meta(meta, e, true);
                            }
                        }
                        "w:txbxContent" => {
                            txbx_depth += 1;
                            let is_vml_standalone =
                                pending_v_textbox_choice.is_some() && pending_wps_txbx.is_none();
                            let wps_info = pending_wps_txbx.take();
                            let v_start = pending_v_textbox_choice.take();
                            let shape_meta = drawing_meta_stack
                                .last()
                                .or_else(|| vml_choice_stack.last());
                            let textbox_id = shape_meta
                                .and_then(|m| m.id.clone())
                                .or_else(|| wps_info.as_ref().and_then(|(_, id)| id.clone()));
                            let name = shape_meta.and_then(|m| m.name.clone());
                            let host_para_idx = ac_stack
                                .last()
                                .filter(|ac| !ac.in_fallback)
                                .and_then(|ac| ac.host_para_idx)
                                .or_else(|| p_stack.last().map(|p| p.index));
                            let tb_idx = textboxes.len();
                            let choice_txbx_span =
                                wps_info.map(|(s, _)| ByteSpan { start: s, end: s });
                            let fallback_textbox_span = if is_vml_standalone {
                                v_start.map(|s| ByteSpan { start: s, end: s })
                            } else {
                                None
                            };
                            textboxes.push(TextboxSpan {
                                index: tb_idx,
                                textbox_id,
                                name,
                                alternate_content_span: None,
                                choice_txbx_span,
                                choice_content_span: None,
                                fallback_textbox_span,
                                fallback_content_span: None,
                                paragraphs: Vec::new(),
                                text: String::new(),
                                fallback_para_spans: Vec::new(),
                                fallback_text: None,
                                host_para_idx,
                            });
                            if let Some(ac) = ac_stack.last_mut() {
                                if !ac.in_fallback {
                                    ac.textbox_indices.push(tb_idx);
                                }
                            }
                            choice_txbx_stack.push(ActiveChoiceTextbox {
                                tb_idx,
                                is_vml_standalone,
                                content_start: ev_start,
                                paragraphs: Vec::new(),
                                fallback_para_spans: Vec::new(),
                            });
                        }
                        "w:tbl" => {
                            let idx = next_table_idx;
                            next_table_idx += 1;
                            let nesting_depth = tbl_stack.len();
                            let parent_table_idx = tbl_stack.last().map(|t| t.index);
                            tbl_stack.push(ActiveTable {
                                index: idx,
                                start: ev_start,
                                rows: 0,
                                current_row_cols: 0,
                                max_cols: 0,
                                nesting_depth,
                                parent_table_idx,
                            });
                        }
                        "w:tr" => {
                            if let Some(t) = tbl_stack.last_mut() {
                                t.rows += 1;
                                t.current_row_cols = 0;
                            }
                        }
                        "w:tc" => {
                            if let Some(t) = tbl_stack.last_mut() {
                                t.current_row_cols += 1;
                                if t.current_row_cols > t.max_cols {
                                    t.max_cols = t.current_row_cols;
                                }
                            }
                        }
                        "w:p" => {
                            let incoming_cf = cf_tracker.current_stack();
                            if !incoming_cf.is_empty() {
                                incoming_complex_fields.push((ev_start, incoming_cf.to_vec()));
                            }
                            let in_table = !tbl_stack.is_empty();
                            let in_textbox = txbx_depth > 0;
                            let mut para_id = None;
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "w14:paraId"
                                    || attr.key.local_name().as_ref() == "paraId"
                                {
                                    para_id = Some(decode_attr_lossy(&attr));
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
                                has_hidden_text: false,
                            });
                        }
                        "w:pPr" => {
                            if let Some(p) = p_stack.last_mut() {
                                p.ppr_depth += 1;
                            }
                        }
                        "w:pStyle" => handle_p_style_tag(e, &mut p_stack),
                        "w:rPr" => {
                            rpr_depth += 1;
                        }
                        "w:r" => {
                            run_stack.push(ActiveRun::new(ev_start));
                        }
                        "w:t" => {
                            in_text = true;
                        }
                        "w:delText" => {
                            in_del_text = true;
                        }
                        "w:instrText" => {
                            in_instr_text = true;
                        }
                        "w:fldData" => {
                            in_fld_data = true;
                            if let Some(r) = run_stack.last_mut() {
                                r.fld_data = None;
                            }
                        }
                        "w:fldChar" => {
                            field_state.handle_fld_char(
                                e,
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                true,
                                txbx_depth,
                                rev_tracker.in_revision(),
                                rev_tracker.del_depth,
                                &mut p_stack,
                                &mut run_stack,
                            );
                        }
                        "w:fldSimple" => {
                            simple_fields_count += 1;
                            if let Some(p) = p_stack.last_mut() {
                                p.has_citations = true;
                            }
                            let idx = field_state.next_field_idx;
                            field_state.next_field_idx += 1;
                            let complex_depth = field_state
                                .field_stack
                                .iter()
                                .filter(|f| f.txbx_depth == txbx_depth)
                                .count();
                            field_state.simple_field_stack.push(ActiveSimpleField {
                                index: idx,
                                open_span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                para_idx: p_stack.last().map(|p| p.index),
                                instr_text: extract_fld_simple_instr(e),
                                display_text: String::new(),
                                in_revision: rev_tracker.in_revision(),
                                txbx_depth,
                                complex_depth,
                            });
                        }
                        "w:sdt" => {
                            sdt_stack.push(ActiveSdt {
                                start: ev_start,
                                sdt_pr_depth: 0,
                                is_citation: false,
                            });
                        }
                        "w:sdtPr" => {
                            if let Some(sdt) = sdt_stack.last_mut() {
                                sdt.sdt_pr_depth += 1;
                            }
                        }
                        "w:tag" => handle_sdt_tag_elem(e, &mut sdt_stack),
                        "w:commentRangeStart" | "w:commentReference" => {
                            handle_comment_marker_elem(qname, e, &mut p_stack, &mut comment_refs);
                        }
                        "m:oMathPara" => {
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
                                wrapped_in_revision: rev_tracker.in_revision(),
                                contains_slash_text: false,
                            });
                        }
                        "m:oMath" => {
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
                                    wrapped_in_revision: rev_tracker.in_revision(),
                                    contains_slash_text: false,
                                });
                            }
                        }
                        "m:t" => {
                            in_math_text = true;
                        }
                        "w:drawing" => {
                            drawing_count += 1;
                            if let Some(p) = p_stack.last_mut() {
                                p.has_drawings = true;
                            }
                            drawing_meta_stack.push(ShapeMeta::default());
                        }
                        "w:softHyphen" => {}
                        "w:br" | "w:cr" => {
                            handle_doc_br_cr(
                                in_del_text,
                                rev_tracker.del_depth,
                                rev_tracker.ins_depth,
                                txbx_depth,
                                &mut p_stack,
                                &field_state.field_stack,
                            );
                        }
                        "w:tab" => {
                            if !run_stack.is_empty()
                                && rpr_depth == 0
                                && p_stack.last().is_some_and(|p| p.ppr_depth == 0)
                            {
                                push_doc_inline_char(
                                    '\t',
                                    rev_tracker.ins_depth,
                                    rev_tracker.del_depth,
                                    txbx_depth,
                                    &mut p_stack,
                                    &mut field_state.field_stack,
                                    &mut field_state.simple_field_stack,
                                );
                            }
                        }
                        _ => {
                            if !rev_tracker.handle_tag(
                                qname,
                                e,
                                true,
                                rpr_depth,
                                !run_stack.is_empty(),
                                &mut p_stack,
                            ) && !handle_bookmark_tag(
                                qname,
                                e,
                                ev_start,
                                ev_end,
                                &p_stack,
                                &mut bookmarks,
                                &mut open_bookmarks,
                            ) {
                                handle_doc_inline_char_tag(
                                    qname,
                                    e,
                                    rev_tracker.ins_depth,
                                    rev_tracker.del_depth,
                                    txbx_depth,
                                    &mut p_stack,
                                    &mut field_state.field_stack,
                                    &mut field_state.simple_field_stack,
                                );
                            }
                        }
                    }
                }
                Event::Empty(ref e) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if fallback_depth > 0 {
                        fb_tracker.handle_empty(
                            qname,
                            e,
                            ev_start,
                            ev_end,
                            &mut ac_stack,
                            &mut textboxes,
                        );
                        continue;
                    }

                    cf_tracker.handle_empty(qname, e);

                    if !found_root && is_root_part_tag(qname) {
                        found_root = true;
                        record_root_open_tag(
                            e,
                            ev_start,
                            ev_end,
                            &mut root_open_tag_span,
                            &mut namespaces,
                            &mut mc_ignorable,
                        );
                    }

                    match qname {
                        "wp:docPr" => {
                            if let Some(meta) = drawing_meta_stack.last_mut() {
                                merge_shape_meta(meta, e, false);
                            }
                        }
                        "wps:cNvPr" => {
                            if let Some(meta) = drawing_meta_stack.last_mut() {
                                merge_shape_meta(meta, e, true);
                            }
                        }
                        "v:textbox" => {
                            pending_v_textbox_choice = None;
                            last_choice_tb_idx = None;
                        }
                        "w:hyperlink"
                            if STRICT && collect_hyperlink_rids && hyperlink_depth == 0 =>
                        {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "r:id" {
                                    let v = crate::decode_attr_lossy(&attr);
                                    if !v.trim().is_empty() {
                                        hyperlink_r_ids.push(v);
                                    }
                                    break;
                                }
                            }
                        }
                        "wps:txbx" => {
                            pending_wps_txbx = None;
                            last_choice_tb_idx = None;
                        }
                        "w:txbxContent" => {
                            let is_vml_standalone =
                                pending_v_textbox_choice.is_some() && pending_wps_txbx.is_none();
                            let wps_info = pending_wps_txbx.take();
                            let v_start = pending_v_textbox_choice.take();
                            let shape_meta = drawing_meta_stack
                                .last()
                                .or_else(|| vml_choice_stack.last());
                            let textbox_id = shape_meta
                                .and_then(|m| m.id.clone())
                                .or_else(|| wps_info.as_ref().and_then(|(_, id)| id.clone()));
                            let name = shape_meta.and_then(|m| m.name.clone());
                            let host_para_idx = ac_stack
                                .last()
                                .filter(|ac| !ac.in_fallback)
                                .and_then(|ac| ac.host_para_idx)
                                .or_else(|| p_stack.last().map(|p| p.index));
                            let tb_idx = textboxes.len();
                            let content_span = ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            };
                            textboxes.push(TextboxSpan {
                                index: tb_idx,
                                textbox_id,
                                name,
                                alternate_content_span: None,
                                choice_txbx_span: wps_info.map(|(s, _)| ByteSpan {
                                    start: s,
                                    end: ev_end,
                                }),
                                choice_content_span: if is_vml_standalone {
                                    None
                                } else {
                                    Some(content_span)
                                },
                                fallback_textbox_span: if is_vml_standalone {
                                    v_start.map(|s| ByteSpan {
                                        start: s,
                                        end: ev_end,
                                    })
                                } else {
                                    None
                                },
                                fallback_content_span: if is_vml_standalone {
                                    Some(content_span)
                                } else {
                                    None
                                },
                                paragraphs: Vec::new(),
                                text: String::new(),
                                fallback_para_spans: Vec::new(),
                                fallback_text: if is_vml_standalone {
                                    Some(String::new())
                                } else {
                                    None
                                },
                                host_para_idx,
                            });
                            if let Some(ac) = ac_stack.last_mut() {
                                if !ac.in_fallback {
                                    ac.textbox_indices.push(tb_idx);
                                }
                            }
                            last_choice_tb_idx = Some(tb_idx);
                        }
                        "w:p" => {
                            let incoming_cf = cf_tracker.current_stack();
                            if !incoming_cf.is_empty() {
                                incoming_complex_fields.push((ev_start, incoming_cf.to_vec()));
                            }
                            let in_table = !tbl_stack.is_empty();
                            let in_textbox = txbx_depth > 0;
                            let mut para_id = None;
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "w14:paraId"
                                    || attr.key.local_name().as_ref() == "paraId"
                                {
                                    para_id = Some(decode_attr_lossy(&attr));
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
                            let p_span = ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            };
                            paragraphs.push(ParagraphSpan {
                                index: idx,
                                span: p_span,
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
                                has_hidden_text: false,
                            });
                            if in_textbox {
                                if let Some(tb) = choice_txbx_stack.last_mut() {
                                    let local_idx = tb.paragraphs.len();
                                    tb.paragraphs.push(TextboxParagraphSpan {
                                        local_index: local_idx,
                                        para_idx: Some(idx),
                                        span: p_span,
                                        text: String::new(),
                                        original_text: String::new(),
                                        final_text: String::new(),
                                    });
                                    if tb.is_vml_standalone {
                                        tb.fallback_para_spans.push(p_span);
                                    }
                                }
                            }
                        }
                        "w:tbl" => {
                            let idx = next_table_idx;
                            next_table_idx += 1;
                            tables.push(TableSpan {
                                index: idx,
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                rows: 0,
                                cols: 0,
                                nesting_depth: tbl_stack.len(),
                                parent_table_idx: tbl_stack.last().map(|t| t.index),
                            });
                        }
                        "w:tr" => {
                            if let Some(t) = tbl_stack.last_mut() {
                                t.rows += 1;
                                t.current_row_cols = 0;
                            }
                        }
                        "w:tc" => {
                            if let Some(t) = tbl_stack.last_mut() {
                                t.current_row_cols += 1;
                                if t.current_row_cols > t.max_cols {
                                    t.max_cols = t.current_row_cols;
                                }
                            }
                        }
                        "w:drawing" => {
                            drawing_count += 1;
                            if let Some(p) = p_stack.last_mut() {
                                p.has_drawings = true;
                            }
                        }
                        "m:oMathPara" => {
                            let para_idx = p_stack.last().map(|p| p.index);
                            if let Some(p) = p_stack.last_mut() {
                                p.has_math = true;
                            }
                            let idx = next_math_idx;
                            next_math_idx += 1;
                            math_spans.push(MathSpan {
                                index: idx,
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                is_display: true,
                                para_idx,
                                wrapped_in_revision: rev_tracker.in_revision(),
                                contains_slash_text: false,
                            });
                        }
                        "m:oMath" => {
                            if !math_stack.last().is_some_and(|m| m.is_display) {
                                let para_idx = p_stack.last().map(|p| p.index);
                                if let Some(p) = p_stack.last_mut() {
                                    p.has_math = true;
                                }
                                let idx = next_math_idx;
                                next_math_idx += 1;
                                math_spans.push(MathSpan {
                                    index: idx,
                                    span: ByteSpan {
                                        start: ev_start,
                                        end: ev_end,
                                    },
                                    is_display: false,
                                    para_idx,
                                    wrapped_in_revision: rev_tracker.in_revision(),
                                    contains_slash_text: false,
                                });
                            }
                        }
                        "w:pStyle" => handle_p_style_tag(e, &mut p_stack),
                        "w:fldChar" => {
                            field_state.handle_fld_char(
                                e,
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                false,
                                txbx_depth,
                                rev_tracker.in_revision(),
                                rev_tracker.del_depth,
                                &mut p_stack,
                                &mut run_stack,
                            );
                        }
                        "w:tag" => handle_sdt_tag_elem(e, &mut sdt_stack),
                        "w:commentRangeStart" | "w:commentReference" => {
                            handle_comment_marker_elem(qname, e, &mut p_stack, &mut comment_refs);
                        }
                        "w:pPr" => {
                            if let Some(p) = p_stack.last_mut() {
                                if p.ppr_depth == 0 && p.p_pr_end.is_none() {
                                    p.p_pr_end = Some(ev_end);
                                }
                            }
                        }
                        "w:br" | "w:cr" => {
                            handle_doc_br_cr(
                                in_del_text,
                                rev_tracker.del_depth,
                                rev_tracker.ins_depth,
                                txbx_depth,
                                &mut p_stack,
                                &field_state.field_stack,
                            );
                        }
                        "w:tab" => {
                            if !run_stack.is_empty()
                                && rpr_depth == 0
                                && p_stack.last().is_some_and(|p| p.ppr_depth == 0)
                            {
                                push_doc_inline_char(
                                    '\t',
                                    rev_tracker.ins_depth,
                                    rev_tracker.del_depth,
                                    txbx_depth,
                                    &mut p_stack,
                                    &mut field_state.field_stack,
                                    &mut field_state.simple_field_stack,
                                );
                            }
                        }
                        "w:softHyphen" => {}
                        "w:fldSimple" => {
                            simple_fields_count += 1;
                            if let Some(p) = p_stack.last_mut() {
                                p.has_citations = true;
                            }
                            let idx = field_state.next_field_idx;
                            field_state.next_field_idx += 1;
                            let span = ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            };
                            field_state.fields.push(FieldSpan {
                                index: idx,
                                begin_run_span: span,
                                separate_run_span: None,
                                end_run_span: Some(span),
                                full_span: span,
                                para_idx: p_stack.last().map(|p| p.index),
                                end_para_idx: p_stack.last().map(|p| p.index),
                                instr_text: extract_fld_simple_instr(e),
                                display_text: String::new(),
                                fld_data: None,
                                balanced: true,
                                in_revision: rev_tracker.in_revision(),
                            });
                        }
                        _ => {
                            if !rev_tracker.handle_tag(
                                qname,
                                e,
                                false,
                                rpr_depth,
                                !run_stack.is_empty(),
                                &mut p_stack,
                            ) && !handle_bookmark_tag(
                                qname,
                                e,
                                ev_start,
                                ev_end,
                                &p_stack,
                                &mut bookmarks,
                                &mut open_bookmarks,
                            ) {
                                handle_doc_inline_char_tag(
                                    qname,
                                    e,
                                    rev_tracker.ins_depth,
                                    rev_tracker.del_depth,
                                    txbx_depth,
                                    &mut p_stack,
                                    &mut field_state.field_stack,
                                    &mut field_state.simple_field_stack,
                                );
                            }
                        }
                    }
                }
                Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => {
                    let Some(decoded) = decode_text_event(&event, ev_start)? else {
                        continue;
                    };
                    let txt = decoded.as_ref();
                    if fallback_depth > 0 {
                        fb_tracker.handle_text(txt);
                        continue;
                    }

                    if in_instr_text {
                        if let Some(active_f) = field_state
                            .field_stack
                            .iter_mut()
                            .rev()
                            .find(|f| f.txbx_depth == txbx_depth)
                            && active_f.separate_run_span.is_none()
                            && rev_tracker.del_depth <= active_f.begin_del_depth
                        {
                            active_f.instr_text.push_str(txt);
                        }
                    } else if in_fld_data {
                        if let Some(r) = run_stack.last_mut() {
                            r.fld_data.get_or_insert_with(String::new).push_str(txt);
                        }
                    } else if in_del_text {
                        if !is_in_field_instruction(&field_state.field_stack, txbx_depth) {
                            if let Some(p) = p_stack.last_mut() {
                                p.original_text.push_str(txt);
                            }
                        }
                    } else if in_text {
                        push_doc_text(
                            txt,
                            rev_tracker.ins_depth,
                            rev_tracker.del_depth,
                            txbx_depth,
                            &mut p_stack,
                            &mut field_state.field_stack,
                            &mut field_state.simple_field_stack,
                        );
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
                    if qname == "mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                        if fallback_depth == 0 {
                            if let Some(ac) = ac_stack.last_mut() {
                                ac.in_fallback = false;
                            }
                        }
                        continue;
                    }
                    if fallback_depth > 0 {
                        fb_tracker.handle_end(qname, ev_end, &mut ac_stack, &mut textboxes);
                        continue;
                    }

                    cf_tracker.handle_end(qname);

                    match qname {
                        "mc:AlternateContent" => {
                            if let Some(ac) = ac_stack.pop() {
                                let ac_span = ByteSpan {
                                    start: ac.start,
                                    end: ev_end,
                                };
                                for tb_idx in ac.textbox_indices {
                                    if let Some(tb) = textboxes.get_mut(tb_idx) {
                                        tb.alternate_content_span = Some(ac_span);
                                    }
                                }
                            }
                        }
                        "w:drawing" => {
                            drawing_meta_stack.pop();
                        }
                        "w:hyperlink" if STRICT && collect_hyperlink_rids => {
                            hyperlink_depth = hyperlink_depth.saturating_sub(1);
                        }
                        _ if is_vml_shape_tag(qname) => {
                            vml_choice_stack.pop();
                            last_choice_tb_idx = None;
                        }
                        "wps:txbx" => {
                            if let Some(tb_idx) = last_choice_tb_idx.take() {
                                if let Some(tb) = textboxes.get_mut(tb_idx) {
                                    if let Some(existing) = tb.choice_txbx_span {
                                        tb.choice_txbx_span = Some(ByteSpan {
                                            start: existing.start,
                                            end: ev_end,
                                        });
                                    }
                                }
                            }
                            pending_wps_txbx = None;
                        }
                        "v:textbox" => {
                            if let Some(tb_idx) = last_choice_tb_idx.take() {
                                if let Some(tb) = textboxes.get_mut(tb_idx) {
                                    if let Some(existing) = tb.fallback_textbox_span {
                                        tb.fallback_textbox_span = Some(ByteSpan {
                                            start: existing.start,
                                            end: ev_end,
                                        });
                                    }
                                }
                            }
                            pending_v_textbox_choice = None;
                        }
                        "w:txbxContent" => {
                            txbx_depth = txbx_depth.saturating_sub(1);
                            if let Some(mut done) = choice_txbx_stack.pop() {
                                done.paragraphs.sort_by_key(|p| p.span.start);
                                for (i, p) in done.paragraphs.iter_mut().enumerate() {
                                    p.local_index = i;
                                }
                                done.fallback_para_spans.sort_by_key(|s| s.start);
                                let text = done
                                    .paragraphs
                                    .iter()
                                    .map(|p| p.final_text.as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                let content_span = ByteSpan {
                                    start: done.content_start,
                                    end: ev_end,
                                };
                                if let Some(tb) = textboxes.get_mut(done.tb_idx) {
                                    if done.is_vml_standalone {
                                        tb.fallback_content_span = Some(content_span);
                                        tb.fallback_para_spans = done.fallback_para_spans;
                                        tb.fallback_text = Some(text.clone());
                                    } else {
                                        tb.choice_content_span = Some(content_span);
                                    }
                                    tb.paragraphs = done.paragraphs;
                                    tb.text = text;
                                }
                                last_choice_tb_idx = Some(done.tb_idx);
                            }
                        }
                        "w:t" => in_text = false,
                        "w:delText" => in_del_text = false,
                        "w:instrText" => in_instr_text = false,
                        "w:fldData" => {
                            in_fld_data = false;
                            if let Some(r) = run_stack.last_mut() {
                                if let Some(raw) = r.fld_data.take() {
                                    let target_idx = r.open_begin_field_idx;
                                    field_state.attach_fld_data(&raw, target_idx);
                                }
                            }
                        }
                        "w:fldChar" => {
                            if let Some(r) = run_stack.last_mut() {
                                r.open_begin_field_idx = None;
                            }
                        }
                        "m:t" => in_math_text = false,
                        "w:rPr" => {
                            rpr_depth = rpr_depth.saturating_sub(1);
                        }
                        "w:rPrChange" | "w:pPrChange" => {
                            rev_tracker.pr_change_depth =
                                rev_tracker.pr_change_depth.saturating_sub(1);
                        }
                        "w:pPr" => {
                            if let Some(p) = p_stack.last_mut() {
                                p.ppr_depth = p.ppr_depth.saturating_sub(1);
                                if p.ppr_depth == 0 && p.p_pr_end.is_none() {
                                    p.p_pr_end = Some(ev_end);
                                }
                            }
                        }
                        "w:r" => {
                            if let Some(r) = run_stack.pop() {
                                let run_span = ByteSpan {
                                    start: r.start,
                                    end: ev_end,
                                };
                                field_state.finalize_run_spans(r, run_span);
                            }
                        }
                        "w:fldSimple" => {
                            if let Some(sf) = field_state.simple_field_stack.pop() {
                                let close_span = ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                };
                                field_state.fields.push(FieldSpan {
                                    index: sf.index,
                                    begin_run_span: sf.open_span,
                                    separate_run_span: Some(sf.open_span),
                                    end_run_span: Some(close_span),
                                    full_span: ByteSpan {
                                        start: sf.open_span.start,
                                        end: ev_end,
                                    },
                                    para_idx: sf.para_idx,
                                    end_para_idx: p_stack.last().map(|p| p.index),
                                    instr_text: sf.instr_text,
                                    display_text: sf.display_text,
                                    fld_data: None,
                                    balanced: true,
                                    in_revision: sf.in_revision,
                                });
                            }
                        }
                        "w:ins" | "w:moveTo" => {
                            rev_tracker.ins_depth = rev_tracker.ins_depth.saturating_sub(1);
                        }
                        "w:del" | "w:moveFrom" => {
                            rev_tracker.del_depth = rev_tracker.del_depth.saturating_sub(1);
                        }
                        "w:sdtPr" => {
                            if let Some(sdt) = sdt_stack.last_mut() {
                                sdt.sdt_pr_depth = sdt.sdt_pr_depth.saturating_sub(1);
                            }
                        }
                        "w:sdt" => {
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
                        "m:oMathPara" => {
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
                        "m:oMath" => {
                            if math_stack.last().is_some_and(|last| !last.is_display)
                                && let Some(m) = math_stack.pop()
                            {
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
                        "w:p" => {
                            if let Some(p) = p_stack.pop() {
                                let p_span = ByteSpan {
                                    start: p.start,
                                    end: ev_end,
                                };
                                if p.in_textbox {
                                    if let Some(tb) = choice_txbx_stack.last_mut() {
                                        let local_idx = tb.paragraphs.len();
                                        tb.paragraphs.push(TextboxParagraphSpan {
                                            local_index: local_idx,
                                            para_idx: Some(p.index),
                                            span: p_span,
                                            text: p.plain_text.clone(),
                                            original_text: p.original_text.clone(),
                                            final_text: p.final_text.clone(),
                                        });
                                        if tb.is_vml_standalone {
                                            tb.fallback_para_spans.push(p_span);
                                        }
                                    }
                                }
                                paragraphs.push(ParagraphSpan {
                                    index: p.index,
                                    span: p_span,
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
                                    has_hidden_text: p.has_hidden_text,
                                });
                            }
                        }
                        "w:tbl" => {
                            if let Some(t) = tbl_stack.pop() {
                                tables.push(TableSpan {
                                    index: t.index,
                                    span: ByteSpan {
                                        start: t.start,
                                        end: ev_end,
                                    },
                                    rows: t.rows,
                                    cols: t.max_cols,
                                    nesting_depth: t.nesting_depth,
                                    parent_table_idx: t.parent_table_idx,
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
        for active_f in field_state.field_stack {
            let end = active_f
                .separate_run_span
                .map_or(active_f.begin_run_span.end, |s| s.end);
            field_state.orphan_fld_chars.push(OrphanFldChar {
                kind: "unclosed_begin".to_string(),
                fld_char_type: "begin".to_string(),
                run_span: active_f.begin_run_span,
                para_idx: active_f.para_idx,
            });
            field_state.fields.push(FieldSpan {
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
                fld_data: active_f.fld_data,
                balanced: false,
                in_revision: active_f.in_revision,
            });
        }

        let revision_stats = rev_tracker.finish();

        paragraphs.sort_by_key(|p| p.index);
        tables.sort_by_key(|t| t.index);
        let mut fields = field_state.fields;
        fields.sort_by_key(|f| f.index);
        let mut orphan_fld_chars = field_state.orphan_fld_chars;
        orphan_fld_chars.sort_by_key(|o| o.run_span.start);
        math_spans.sort_by_key(|m| m.index);
        textboxes.sort_by_key(|t| t.index);

        let mut missing_ignorable_prefixes = Vec::new();
        for prefix in &mc_ignorable {
            if !namespaces.iter().any(|(ns, _)| ns == prefix) {
                missing_ignorable_prefixes.push(prefix.clone());
            }
        }
        let ignorable_ok = missing_ignorable_prefixes.is_empty();

        Ok((
            Self {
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
                textboxes,
                incoming_complex_fields,
            },
            hyperlink_r_ids,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_paired_alternate_content_and_standalone_textboxes() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><mc:AlternateContent>"#,
            r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="2" name="Box Alpha"/><wps:wsp><wps:cNvPr id="0" name=""/><wps:txbx><w:txbxContent><w:p><w:r><w:t>Line 1</w:t></w:r></w:p><w:p><w:r><w:t>Line 2</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
            r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1026" alt="Box Alpha"><v:textbox><w:txbxContent><w:p><w:r><w:t>Line 1</w:t></w:r></w:p><w:p><w:r><w:t>Line 2</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
            r#"</mc:AlternateContent></w:r></w:p>"#,
            r#"<w:p><w:r><w:pict><v:rect id="VmlBox" alt="Legacy VML"><v:textbox><w:txbxContent><w:p><w:r><w:t>Legacy text</w:t></w:r></w:p></w:txbxContent></v:textbox></v:rect></w:pict></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="9" name="WpsOnly"/><wps:wsp><wps:txbx><w:txbxContent/></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.textboxes.len(), 3);

        let tb0 = &idx.textboxes[0];
        assert_eq!(tb0.textbox_id.as_deref(), Some("2"));
        assert_eq!(tb0.name.as_deref(), Some("Box Alpha"));
        assert_eq!(tb0.host_para_idx, Some(0));
        assert!(tb0.alternate_content_span.is_some());
        assert!(
            tb0.choice_txbx_span
                .unwrap()
                .slice(doc)
                .starts_with("<wps:txbx>")
        );
        assert!(
            tb0.choice_content_span
                .unwrap()
                .slice(doc)
                .starts_with("<w:txbxContent>")
        );
        assert!(
            tb0.fallback_textbox_span
                .unwrap()
                .slice(doc)
                .starts_with("<v:textbox>")
        );
        assert!(
            tb0.fallback_content_span
                .unwrap()
                .slice(doc)
                .starts_with("<w:txbxContent>")
        );
        assert_eq!(tb0.paragraphs.len(), 2);
        assert_eq!(tb0.text, "Line 1\nLine 2");
        assert_eq!(tb0.fallback_para_spans.len(), 2);
        assert_eq!(tb0.fallback_text.as_deref(), Some("Line 1\nLine 2"));

        let tb1 = &idx.textboxes[1];
        assert_eq!(tb1.textbox_id.as_deref(), Some("VmlBox"));
        assert_eq!(tb1.name.as_deref(), Some("Legacy VML"));
        assert!(tb1.choice_content_span.is_none());
        assert!(tb1.fallback_textbox_span.is_some());
        assert!(tb1.fallback_content_span.is_some());
        assert_eq!(tb1.text, "Legacy text");
        assert_eq!(tb1.fallback_para_spans.len(), 1);

        let tb2 = &idx.textboxes[2];
        assert_eq!(tb2.textbox_id.as_deref(), Some("9"));
        assert_eq!(tb2.name.as_deref(), Some("WpsOnly"));
        assert!(tb2.choice_txbx_span.is_some());
        assert!(tb2.choice_content_span.is_some());
        assert!(tb2.fallback_content_span.is_none());
        assert_eq!(tb2.paragraphs.len(), 0);
        assert_eq!(tb2.text, "");
    }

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
        assert_eq!(
            idx.revision_stats.unpaired_move_markers,
            vec!["moveToRangeStart:15"]
        );
        assert_eq!(idx.paragraphs[0].original_text, "Moved source.");
        assert_eq!(idx.paragraphs[0].final_text, "");
        assert_eq!(idx.paragraphs[1].original_text, "");
        assert_eq!(idx.paragraphs[1].final_text, "Moved source.");
    }

    #[test]
    fn indexes_nested_tables_with_depth_parent_and_accurate_outer_cols() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Outer Before</w:t></w:r></w:p>"#,
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Inner A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Inner B</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Inner C</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Inner D</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Inner E</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Inner F</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
            r#"<w:p><w:r><w:t>Outer After</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Outer Right</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Row2 Left</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Row2 Right</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.tables.len(), 2);

        let outer = &idx.tables[0];
        assert_eq!(outer.index, 0);
        assert_eq!(outer.nesting_depth, 0);
        assert_eq!(outer.parent_table_idx, None);
        assert_eq!(outer.rows, 2);
        assert_eq!(outer.cols, 2);

        let inner = &idx.tables[1];
        assert_eq!(inner.index, 1);
        assert_eq!(inner.nesting_depth, 1);
        assert_eq!(inner.parent_table_idx, Some(0));
        assert_eq!(inner.rows, 2);
        assert_eq!(inner.cols, 3);
    }

    #[test]
    fn indexes_hidden_text_vanish_and_web_hidden_respecting_val_off_and_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden A</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:webHidden w:val="1"/></w:rPr><w:t>Hidden B</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vanish w:val="0"/></w:rPr><w:t>Visible C</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:rPrChange w:id="1" w:author="A"><w:rPr><w:vanish/></w:rPr></w:rPrChange></w:rPr><w:t>Visible D</w:t></w:r></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>Choice</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:rPr><w:vanish/></w:rPr><w:t>Fb</w:t></w:r></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 5);
        assert!(idx.paragraphs[0].has_hidden_text);
        assert!(idx.paragraphs[1].has_hidden_text);
        assert!(!idx.paragraphs[2].has_hidden_text);
        assert!(!idx.paragraphs[3].has_hidden_text);
        assert!(!idx.paragraphs[4].has_hidden_text);
    }

    #[test]
    fn indexes_fldsimple_fields_with_instr_and_display_text() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:fldSimple w:instr=" CITATION Smith2020 \l 1033 "><w:r><w:t>(Smith, 2020)</w:t></w:r></w:fldSimple>"#,
            r#"<w:fldSimple w:instr=" BIBLIOGRAPHY "/></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.simple_fields_count, 2);
        assert_eq!(idx.fields.len(), 2);
        assert_eq!(idx.fields[0].instr_text, " CITATION Smith2020 \\l 1033 ");
        assert_eq!(idx.fields[0].display_text, "(Smith, 2020)");
        assert!(idx.fields[0].balanced);
        assert!(idx.fields[0].separate_run_span.is_some());
        assert_eq!(idx.fields[1].instr_text, " BIBLIOGRAPHY ");
        assert_eq!(idx.fields[1].display_text, "");
        assert!(idx.fields[1].balanced);
        assert!(idx.fields[1].separate_run_span.is_none());
    }

    #[test]
    fn parse_preserves_utf8_cjk_attributes_and_namespaces() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
            r#"<w:p w14:paraId="1A2B"><w:pPr><w:pStyle w:val="标题一"/></w:pPr><w:ins w:id="1" w:author="Author A"><w:r><w:t>实验样本</w:t></w:r></w:ins></w:p>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="ZOTERO_TEST"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Ref</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert!(idx.ignorable_ok);
        assert_eq!(idx.paragraphs[0].style.as_deref(), Some("标题一"));
        assert_eq!(idx.paragraphs[0].para_id.as_deref(), Some("1A2B"));
        assert_eq!(idx.revision_stats.authors, vec!["Author A"]);
        assert_eq!(idx.sdt_citation_spans.len(), 1);
    }

    #[test]
    fn decodes_w_sym_nobreak_hyphen_and_soft_hyphen_across_revisions_and_cjk() {
        assert_eq!(decode_w_sym(Some("Symbol"), Some("F061")), Some('α'));
        assert_eq!(decode_w_sym(Some("symbol"), Some("F0B1")), Some('±'));
        assert_eq!(decode_w_sym(Some("Symbol"), Some("0x44")), Some('Δ'));
        assert_eq!(decode_w_sym(Some("Symbol"), Some("F056")), Some('ς'));
        assert_eq!(decode_w_sym(Some("Symbol"), Some("F0A3")), Some('≤'));
        assert_eq!(decode_w_sym(Some("Symbol"), Some("F0AE")), Some('→'));
        assert_eq!(decode_w_sym(Some("Arial"), Some("00B0")), Some('°'));
        assert_eq!(decode_w_sym(Some("Wingdings"), Some("F0FC")), None);

        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>非</w:t><w:noBreakHyphen/><w:t>断行</w:t><w:softHyphen/><w:sym w:font="Symbol" w:char="F061"/><w:t> </w:t><w:sym w:font="Symbol" w:char="F0B1"></w:sym><w:t> 1</w:t></w:r>"#,
            r#"<w:ins w:id="1" w:author="Ed"><w:r><w:sym w:font="Symbol" w:char="F044"/><w:noBreakHyphen/><w:t>T</w:t></w:r></w:ins>"#,
            r#"<w:del w:id="2" w:author="Ed"><w:r><w:sym w:font="Symbol" w:char="F062"/></w:r></w:del>"#,
            r#"<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 1);
        assert_eq!(
            idx.paragraphs[0].final_text,
            "非\u{2011}断行α ± 1Δ\u{2011}T"
        );
        assert_eq!(idx.paragraphs[0].original_text, "非\u{2011}断行α ± 1β");
    }

    #[test]
    fn indexes_fld_data_on_begin_and_guards_field_display_text_against_w_del() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"><w:fldData xml:space="preserve">  SGVsbG8=  </w:fldData></w:fldChar></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:del w:id="1" w:author="Ed"><w:r><w:t>old</w:t><w:noBreakHyphen/><w:sym w:font="Symbol" w:char="F061"/></w:r></w:del>"#,
            r#"<w:ins w:id="2" w:author="Ed"><w:r><w:t>(Smith, 2024)</w:t></w:r></w:ins>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.fields.len(), 1);
        assert_eq!(idx.fields[0].fld_data.as_deref(), Some("SGVsbG8="));
        assert_eq!(idx.fields[0].display_text, "(Smith, 2024)");
    }

    #[test]
    fn self_closing_w_ppr_sets_p_pr_end_without_leaking_ppr_depth() {
        let doc1 = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr/><w:r><w:t>x</w:t></w:r></w:p></w:body></w:document>"#;
        let idx1 = DocumentIndex::parse(doc1).unwrap();
        assert_eq!(idx1.paragraphs.len(), 1);
        assert_eq!(idx1.paragraphs[0].p_pr_end, doc1.find("<w:r>"));
        assert_eq!(idx1.paragraphs[0].style, None);
        assert_eq!(idx1.paragraphs[0].plain_text, "x");
        assert_eq!(idx1.paragraphs[0].final_text, "x");

        let doc2 = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>x</w:t></w:r></w:p></w:body></w:document>"#;
        let idx2 = DocumentIndex::parse(doc2).unwrap();
        assert_eq!(idx2.paragraphs.len(), 1);
        assert_eq!(idx2.paragraphs[0].style.as_deref(), Some("Heading1"));
        assert_eq!(idx2.paragraphs[0].p_pr_end, doc2.find("<w:r>"));
        assert_eq!(idx2.paragraphs[0].plain_text, "x");
        assert_eq!(idx2.paragraphs[0].final_text, "x");
    }

    #[test]
    fn ppr_tab_stops_do_not_emit_tabs_while_inline_run_tabs_do() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" "#,
            r#"xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="4536"/><w:tab w:val="right" w:pos="9072"/></w:tabs></w:pPr><w:r><w:t>Prose without inline tabs.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="4536"/><w:tab w:val="right" w:pos="9072"/></w:tabs></w:pPr><w:r><w:tab/></w:r><m:oMath><m:r><m:t>E=mc^2</m:t></m:r></m:oMath><w:r><w:tab></w:tab></w:r><w:r><w:t>(1)</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><mc:AlternateContent>"#,
            r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="1" name="Note"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="1800"/><w:tab w:val="right" w:pos="3600"/></w:tabs></w:pPr><w:r><w:t>ChoiceBox</w:t><w:tab/><w:t>Col2</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
            r#"<mc:Fallback><w:pict><v:rect><v:textbox><w:txbxContent>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="center" w:pos="1800"/><w:tab w:val="right" w:pos="3600"/></w:tabs></w:pPr><w:r><w:t>FallbackBox</w:t><w:tab/><w:t>Col2</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></v:textbox></v:rect></w:pict></mc:Fallback>"#,
            r#"</mc:AlternateContent></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs[0].plain_text, "Prose without inline tabs.");
        assert_eq!(idx.paragraphs[0].final_text, "Prose without inline tabs.");
        assert_eq!(
            idx.paragraphs[0].original_text,
            "Prose without inline tabs."
        );
        assert_eq!(idx.paragraphs[1].plain_text, "\t\t(1)");
        assert_eq!(idx.paragraphs[1].final_text, "\t\t(1)");
        assert_eq!(idx.paragraphs[1].original_text, "\t\t(1)");
        assert_eq!(idx.textboxes.len(), 1);
        assert_eq!(idx.textboxes[0].text, "ChoiceBox\tCol2");
        assert_eq!(
            idx.textboxes[0].fallback_text.as_deref(),
            Some("FallbackBox\tCol2")
        );
    }
}
