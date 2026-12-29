use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::index::{
    FldCharKind, decode_text_event, is_citation_tag_val, is_root_part_tag, parse_fld_char_kind,
};
use crate::{SpanError, decode_attr_lossy};

/// Lightweight single-pass structural counters parsed without building a full `DocumentIndex`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentStats {
    pub namespaces_count: usize,
    pub mc_ignorable_count: usize,
    pub ignorable_ok: bool,
    pub missing_ignorable_prefixes: Vec<String>,
    pub paragraphs: usize,
    pub tables: usize,
    pub drawings: usize,
    pub inline_omath: usize,
    pub display_omath_para: usize,
    pub math_blocks: usize,
    pub ins_count: usize,
    pub del_count: usize,
    pub move_from_count: usize,
    pub move_to_count: usize,
    pub tbl_grid_change_count: usize,
    pub revisions_count: usize,
    pub revision_max_id: u64,
    pub revision_authors: Vec<String>,
    pub comment_refs: usize,
    pub comments_count: usize,
    pub fields: usize,
    pub simple_fields: usize,
}

/// A single `<w:p>` emitted during streaming traversal without retaining a full `DocumentIndex`.
#[derive(Debug, Clone)]
pub struct StreamedPara<'a> {
    pub index: usize,
    pub in_table: bool,
    pub style: Option<&'a str>,
    pub para_xml: &'a str,
    pub final_text: &'a str,
    pub original_text: &'a str,
    pub has_math: bool,
    pub has_citations: bool,
    pub has_drawings: bool,
}

/// Match returned by [`search_paragraphs_streaming`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingSearchHit {
    pub para_idx: usize,
    pub in_table: bool,
    pub style: Option<String>,
    pub text: String,
}

fn push_unique_str(vec: &mut Vec<String>, val: String) {
    if !val.is_empty() && !vec.iter().any(|existing| existing == &val) {
        vec.push(val);
    }
}

fn record_rev_attrs_bytes(e: &quick_xml::events::BytesStart<'_>, stats: &mut DocumentStats) {
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            "w:id" => {
                if let Ok(n) = decode_attr_lossy(&attr).trim().parse::<u64>() {
                    stats.revision_max_id = stats.revision_max_id.max(n);
                }
            }
            "w:author" => {
                push_unique_str(&mut stats.revision_authors, decode_attr_lossy(&attr));
            }
            _ => {}
        }
    }
}

#[inline]
fn decode_utf16_bom_if_present(xml_bytes: &[u8]) -> Result<Option<String>, SpanError> {
    if xml_bytes.starts_with(&[0xFF, 0xFE]) || xml_bytes.starts_with(&[0xFE, 0xFF]) {
        crate::decode_text_bytes_to_string(xml_bytes)
            .map(Some)
            .map_err(|detail| SpanError::XmlParse { offset: 0, detail })
    } else {
        Ok(None)
    }
}

#[inline]
fn collect_root_part_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    namespaces: &mut Vec<String>,
    mc_ignorable: &mut Vec<String>,
) {
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        if let Some(prefix) = k.strip_prefix("xmlns:") {
            namespaces.push(prefix.to_string());
        } else if k == "xmlns" {
            namespaces.push(String::new());
        } else if k == "mc:Ignorable" {
            mc_ignorable.extend(
                decode_attr_lossy(&attr)
                    .split_whitespace()
                    .map(str::to_string),
            );
        }
    }
}

#[inline]
fn record_common_stats_tag(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    stats: &mut DocumentStats,
) {
    match qname {
        "w:p" => stats.paragraphs += 1,
        "w:tbl" => stats.tables += 1,
        "w:drawing" => stats.drawings += 1,
        "w:comment" => stats.comments_count += 1,
        "w:commentReference" => stats.comment_refs += 1,
        "w:fldSimple" => {
            stats.simple_fields += 1;
            stats.fields += 1;
        }
        "w:ins" => {
            stats.ins_count += 1;
            record_rev_attrs_bytes(e, stats);
        }
        "w:del" => {
            stats.del_count += 1;
            record_rev_attrs_bytes(e, stats);
        }
        "w:moveFrom" => {
            stats.move_from_count += 1;
            record_rev_attrs_bytes(e, stats);
        }
        "w:moveTo" => {
            stats.move_to_count += 1;
            record_rev_attrs_bytes(e, stats);
        }
        "w:tblGridChange" => {
            stats.tbl_grid_change_count += 1;
            record_rev_attrs_bytes(e, stats);
        }
        "w:moveFromRangeStart"
        | "w:moveToRangeStart"
        | "w:rPrChange"
        | "w:pPrChange"
        | "w:sectPrChange"
        | "w:tblPrChange"
        | "w:tcPrChange"
        | "w:trPrChange" => {
            record_rev_attrs_bytes(e, stats);
        }
        "w:fldChar" => {
            if parse_fld_char_kind(e) == Some(FldCharKind::Begin) {
                stats.fields += 1;
            }
        }
        _ => {}
    }
}

impl DocumentStats {
    /// Streams raw OOXML bytes (`word/document.xml`, `word/comments.xml`, header/footer, etc.)
    /// in a single forward pass using a tiny reusable byte buffer without constructing `DocumentIndex`.
    pub fn scan_streaming(xml_bytes: &[u8]) -> Result<Self, SpanError> {
        let decoded_utf16 = decode_utf16_bom_if_present(xml_bytes)?;
        let effective_bytes = match &decoded_utf16 {
            Some(s) => s.as_bytes(),
            None => xml_bytes
                .strip_prefix(&[0xEF, 0xBB, 0xBF])
                .unwrap_or(xml_bytes),
        };
        let mut reader = Reader::from_reader(effective_bytes);
        reader.config_mut().trim_text(false);

        let mut buf = Vec::with_capacity(4096);
        let mut stats = Self::default();
        let mut found_root = false;
        let mut namespaces: Vec<String> = Vec::new();
        let mut mc_ignorable: Vec<String> = Vec::new();
        let mut fallback_depth = 0usize;
        let mut math_display_stack: Vec<bool> = Vec::new();

        loop {
            buf.clear();
            let ev_pos = reader.buffer_position() as usize;
            let event = reader
                .read_event_into(&mut buf)
                .map_err(|e| SpanError::XmlParse {
                    offset: ev_pos,
                    detail: e.to_string(),
                })?;

            match event {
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

                    if !found_root && is_root_part_tag(qname) {
                        found_root = true;
                        collect_root_part_attrs(e, &mut namespaces, &mut mc_ignorable);
                    }

                    match qname {
                        "m:oMathPara" => math_display_stack.push(true),
                        "m:oMath" => {
                            if !math_display_stack.last().is_some_and(|&d| d) {
                                math_display_stack.push(false);
                            }
                        }
                        _ => record_common_stats_tag(qname, e, &mut stats),
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth > 0 {
                        continue;
                    }
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if !found_root && is_root_part_tag(qname) {
                        found_root = true;
                        collect_root_part_attrs(e, &mut namespaces, &mut mc_ignorable);
                    }

                    match qname {
                        "m:oMathPara" => stats.display_omath_para += 1,
                        "m:oMath" => {
                            if !math_display_stack.last().is_some_and(|&d| d) {
                                stats.inline_omath += 1;
                            }
                        }
                        _ => record_common_stats_tag(qname, e, &mut stats),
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
                    match qname {
                        "m:oMathPara" => {
                            if math_display_stack.pop() == Some(true) {
                                stats.display_omath_para += 1;
                            }
                        }
                        "m:oMath" => {
                            if math_display_stack.last() == Some(&false) {
                                math_display_stack.pop();
                                stats.inline_omath += 1;
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        stats.namespaces_count = namespaces.len();
        stats.mc_ignorable_count = mc_ignorable.len();
        stats.missing_ignorable_prefixes = mc_ignorable
            .into_iter()
            .filter(|prefix| !namespaces.iter().any(|ns| ns == prefix))
            .collect();
        stats.ignorable_ok = stats.missing_ignorable_prefixes.is_empty();
        stats.math_blocks = stats.inline_omath + stats.display_omath_para;
        stats.revisions_count = stats.ins_count
            + stats.del_count
            + stats.move_from_count
            + stats.move_to_count
            + stats.tbl_grid_change_count;

        Ok(stats)
    }
}

#[derive(Debug, Default)]
struct ActiveStreamPara {
    index: usize,
    start: usize,
    ppr_depth: usize,
    in_table: bool,
    has_style: bool,
    style: String,
    final_text: String,
    original_text: String,
    has_math: bool,
    has_citations: bool,
    has_drawings: bool,
}

impl ActiveStreamPara {
    fn reset(&mut self, index: usize, start: usize, in_table: bool) {
        self.index = index;
        self.start = start;
        self.ppr_depth = 0;
        self.in_table = in_table;
        self.has_style = false;
        self.style.clear();
        self.final_text.clear();
        self.original_text.clear();
        self.has_math = false;
        self.has_citations = false;
        self.has_drawings = false;
    }

    #[inline]
    fn push_inline_char(&mut self, ch: char, ins_depth: usize, del_depth: usize) {
        if del_depth == 0 {
            self.final_text.push(ch);
        }
        if ins_depth == 0 {
            self.original_text.push(ch);
        }
    }
}

struct PendingStreamPara {
    index: usize,
    start: usize,
    end: usize,
    in_table: bool,
    style: Option<String>,
    final_text: String,
    original_text: String,
    has_math: bool,
    has_citations: bool,
    has_drawings: bool,
}

#[inline]
fn is_stream_in_field_instr(field_sep_stack: &[(usize, bool)], txbx_depth: usize) -> bool {
    field_sep_stack
        .iter()
        .any(|&(d, has_sep)| d == txbx_depth && !has_sep)
}

#[inline]
fn handle_stream_inline_char_tag(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    p_stack: &mut [ActiveStreamPara],
    run_depth: usize,
    rpr_depth: usize,
    ins_depth: usize,
    del_depth: usize,
    in_field_instr: bool,
) -> bool {
    match qname {
        "w:tab" => {
            if !in_field_instr
                && run_depth > 0
                && rpr_depth == 0
                && let Some(p) = p_stack.last_mut()
                && p.ppr_depth == 0
            {
                p.push_inline_char('\t', ins_depth, del_depth);
            }
            true
        }
        "w:noBreakHyphen" => {
            if !in_field_instr && let Some(p) = p_stack.last_mut() {
                p.push_inline_char('\u{2011}', ins_depth, del_depth);
            }
            true
        }
        "w:sym" => {
            if !in_field_instr
                && let Some(ch) = crate::index::decode_w_sym_elem(e)
                && let Some(p) = p_stack.last_mut()
            {
                p.push_inline_char(ch, ins_depth, del_depth);
            }
            true
        }
        _ => false,
    }
}

#[inline]
fn handle_stream_p_style(e: &quick_xml::events::BytesStart<'_>, p_stack: &mut [ActiveStreamPara]) {
    if let Some(p) = p_stack.last_mut()
        && p.ppr_depth == 1
        && !p.has_style
    {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref() == "w:val" {
                p.style = decode_attr_lossy(&attr);
                p.has_style = true;
            }
        }
    }
}

#[inline]
fn handle_stream_fld_char(
    e: &quick_xml::events::BytesStart<'_>,
    txbx_depth: usize,
    p_stack: &mut [ActiveStreamPara],
    field_sep_stack: &mut Vec<(usize, bool)>,
) {
    match parse_fld_char_kind(e) {
        Some(FldCharKind::Begin) => {
            if let Some(p) = p_stack.last_mut() {
                p.has_citations = true;
            }
            field_sep_stack.push((txbx_depth, false));
        }
        Some(FldCharKind::Separate) => {
            if let Some((_, has_sep)) = field_sep_stack
                .iter_mut()
                .rev()
                .find(|(d, _)| *d == txbx_depth)
            {
                *has_sep = true;
            }
        }
        Some(FldCharKind::End) => {
            if let Some(pos) = field_sep_stack.iter().rposition(|(d, _)| *d == txbx_depth) {
                field_sep_stack.remove(pos);
            }
        }
        None => {}
    }
}

#[inline]
fn handle_stream_sdt_tag(e: &quick_xml::events::BytesStart<'_>, sdt_stack: &mut [(usize, bool)]) {
    if let Some((sdt_pr_depth, is_cit)) = sdt_stack.last_mut()
        && *sdt_pr_depth > 0
    {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref() == "w:val" && is_citation_tag_val(&decode_attr_lossy(&attr)) {
                *is_cit = true;
            }
        }
    }
}

#[inline]
fn handle_stream_br_cr(
    in_del_text: bool,
    del_depth: usize,
    ins_depth: usize,
    in_field_instr: bool,
    p_stack: &mut [ActiveStreamPara],
) {
    if in_field_instr {
        return;
    }
    if in_del_text || del_depth > 0 {
        if let Some(p) = p_stack.last_mut() {
            p.original_text.push('\n');
        }
    } else if let Some(p) = p_stack.last_mut() {
        p.final_text.push(' ');
        if ins_depth == 0 {
            p.original_text.push(' ');
        }
    }
}

struct StreamParaState {
    p_stack: Vec<ActiveStreamPara>,
    pending_nested: Vec<PendingStreamPara>,
    spare_para: Option<ActiveStreamPara>,
    sdt_citation_stack: Vec<(usize, bool)>,
    field_sep_stack: Vec<(usize, bool)>,
    tbl_depth: usize,
    txbx_depth: usize,
    run_depth: usize,
    rpr_depth: usize,
    ins_depth: usize,
    del_depth: usize,
    fallback_depth: usize,
    next_para_idx: usize,
    in_text: bool,
    in_del_text: bool,
}

impl StreamParaState {
    fn new() -> Self {
        Self {
            p_stack: Vec::with_capacity(2),
            pending_nested: Vec::new(),
            spare_para: Some(ActiveStreamPara::default()),
            sdt_citation_stack: Vec::new(),
            field_sep_stack: Vec::new(),
            tbl_depth: 0,
            txbx_depth: 0,
            run_depth: 0,
            rpr_depth: 0,
            ins_depth: 0,
            del_depth: 0,
            fallback_depth: 0,
            next_para_idx: 0,
            in_text: false,
            in_del_text: false,
        }
    }

    #[inline]
    fn handle_common_tag(&mut self, qname: &str, e: &quick_xml::events::BytesStart<'_>) {
        match qname {
            "w:pStyle" => handle_stream_p_style(e, &mut self.p_stack),
            "w:fldSimple" => {
                if let Some(p) = self.p_stack.last_mut() {
                    p.has_citations = true;
                }
            }
            "w:fldChar" => {
                handle_stream_fld_char(
                    e,
                    self.txbx_depth,
                    &mut self.p_stack,
                    &mut self.field_sep_stack,
                );
            }
            "w:tag" => handle_stream_sdt_tag(e, &mut self.sdt_citation_stack),
            "m:oMath" | "m:oMathPara" => {
                if let Some(p) = self.p_stack.last_mut() {
                    p.has_math = true;
                }
            }
            "w:drawing" => {
                if let Some(p) = self.p_stack.last_mut() {
                    p.has_drawings = true;
                }
            }
            "w:br" | "w:cr" => {
                let in_field_instr =
                    is_stream_in_field_instr(&self.field_sep_stack, self.txbx_depth);
                handle_stream_br_cr(
                    self.in_del_text,
                    self.del_depth,
                    self.ins_depth,
                    in_field_instr,
                    &mut self.p_stack,
                );
            }
            _ => {
                let in_field_instr =
                    is_stream_in_field_instr(&self.field_sep_stack, self.txbx_depth);
                handle_stream_inline_char_tag(
                    qname,
                    e,
                    &mut self.p_stack,
                    self.run_depth,
                    self.rpr_depth,
                    self.ins_depth,
                    self.del_depth,
                    in_field_instr,
                );
            }
        }
    }
}

/// Streams `<w:p>` elements over `xml_bytes` in a single zero-copy pass (skipping `<mc:Fallback>`),
/// invoking `visitor` for each paragraph without storing a `DocumentIndex`.
pub fn scan_paragraphs_streaming<F>(xml_bytes: &[u8], mut visitor: F) -> Result<(), SpanError>
where
    F: FnMut(StreamedPara<'_>) -> Result<(), SpanError>,
{
    let decoded_utf16 = decode_utf16_bom_if_present(xml_bytes)?;
    let xml = match decoded_utf16.as_deref() {
        Some(s) => s,
        None => {
            let utf8_bytes = xml_bytes
                .strip_prefix(&[0xEF, 0xBB, 0xBF])
                .unwrap_or(xml_bytes);
            std::str::from_utf8(utf8_bytes).map_err(|e| SpanError::XmlParse {
                offset: e.valid_up_to(),
                detail: e.to_string(),
            })?
        }
    };

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut st = StreamParaState::new();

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
                if qname == "mc:Fallback" {
                    st.fallback_depth += 1;
                    continue;
                }
                if st.fallback_depth > 0 {
                    continue;
                }

                match qname {
                    "w:tbl" => st.tbl_depth += 1,
                    "w:txbxContent" => st.txbx_depth += 1,
                    "w:r" => st.run_depth += 1,
                    "w:rPr" => st.rpr_depth += 1,
                    "w:p" => {
                        let idx = st.next_para_idx;
                        st.next_para_idx += 1;
                        let mut p = st.spare_para.take().unwrap_or_default();
                        p.reset(idx, ev_start, st.tbl_depth > 0);
                        st.p_stack.push(p);
                    }
                    "w:pPr" => {
                        if let Some(p) = st.p_stack.last_mut() {
                            p.ppr_depth += 1;
                        }
                    }
                    "w:ins" | "w:moveTo" => st.ins_depth += 1,
                    "w:del" | "w:moveFrom" => st.del_depth += 1,
                    "w:t" => st.in_text = true,
                    "w:delText" => st.in_del_text = true,
                    "w:sdt" => st.sdt_citation_stack.push((0, false)),
                    "w:sdtPr" => {
                        if let Some((sdt_pr_depth, _)) = st.sdt_citation_stack.last_mut() {
                            *sdt_pr_depth += 1;
                        }
                    }
                    _ => st.handle_common_tag(qname, e),
                }
            }
            Event::Empty(ref e) => {
                if st.fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                match qname {
                    "w:p" => {
                        let idx = st.next_para_idx;
                        st.next_para_idx += 1;
                        let in_table = st.tbl_depth > 0;
                        if st.p_stack.is_empty() {
                            visitor(StreamedPara {
                                index: idx,
                                in_table,
                                style: None,
                                para_xml: &xml[ev_start..ev_end],
                                final_text: "",
                                original_text: "",
                                has_math: false,
                                has_citations: false,
                                has_drawings: false,
                            })?;
                        } else {
                            st.pending_nested.push(PendingStreamPara {
                                index: idx,
                                start: ev_start,
                                end: ev_end,
                                in_table,
                                style: None,
                                final_text: String::new(),
                                original_text: String::new(),
                                has_math: false,
                                has_citations: false,
                                has_drawings: false,
                            });
                        }
                    }
                    _ => st.handle_common_tag(qname, e),
                }
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)
                if (st.in_text || st.in_del_text) && st.fallback_depth == 0 =>
            {
                if is_stream_in_field_instr(&st.field_sep_stack, st.txbx_depth) {
                    continue;
                }
                let Some(decoded) = decode_text_event(&event, ev_start)? else {
                    continue;
                };
                let Some(p) = st.p_stack.last_mut() else {
                    continue;
                };
                let txt = decoded.as_ref();
                if st.in_del_text {
                    p.original_text.push_str(txt);
                } else if st.in_text {
                    if st.del_depth == 0 {
                        p.final_text.push_str(txt);
                    }
                    if st.ins_depth == 0 {
                        p.original_text.push_str(txt);
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    st.fallback_depth = st.fallback_depth.saturating_sub(1);
                    continue;
                }
                if st.fallback_depth > 0 {
                    continue;
                }

                match qname {
                    "w:t" => st.in_text = false,
                    "w:delText" => st.in_del_text = false,
                    "w:txbxContent" => st.txbx_depth = st.txbx_depth.saturating_sub(1),
                    "w:r" => st.run_depth = st.run_depth.saturating_sub(1),
                    "w:rPr" => st.rpr_depth = st.rpr_depth.saturating_sub(1),
                    "w:pPr" => {
                        if let Some(p) = st.p_stack.last_mut() {
                            p.ppr_depth = p.ppr_depth.saturating_sub(1);
                        }
                    }
                    "w:ins" | "w:moveTo" => st.ins_depth = st.ins_depth.saturating_sub(1),
                    "w:del" | "w:moveFrom" => st.del_depth = st.del_depth.saturating_sub(1),
                    "w:sdtPr" => {
                        if let Some((sdt_pr_depth, _)) = st.sdt_citation_stack.last_mut() {
                            *sdt_pr_depth = sdt_pr_depth.saturating_sub(1);
                        }
                    }
                    "w:sdt" => {
                        if let Some((_, true)) = st.sdt_citation_stack.pop()
                            && let Some(p) = st.p_stack.last_mut()
                        {
                            p.has_citations = true;
                        }
                    }
                    "w:p" => {
                        if let Some(p) = st.p_stack.pop() {
                            if st.p_stack.is_empty() {
                                let res = visitor(StreamedPara {
                                    index: p.index,
                                    in_table: p.in_table,
                                    style: p.has_style.then_some(p.style.as_str()),
                                    para_xml: &xml[p.start..ev_end],
                                    final_text: p.final_text.as_str(),
                                    original_text: p.original_text.as_str(),
                                    has_math: p.has_math,
                                    has_citations: p.has_citations,
                                    has_drawings: p.has_drawings,
                                });
                                if st.spare_para.is_none() {
                                    st.spare_para = Some(p);
                                }
                                res?;
                                if !st.pending_nested.is_empty() {
                                    st.pending_nested.sort_by_key(|np| np.index);
                                    for np in st.pending_nested.drain(..) {
                                        visitor(StreamedPara {
                                            index: np.index,
                                            in_table: np.in_table,
                                            style: np.style.as_deref(),
                                            para_xml: &xml[np.start..np.end],
                                            final_text: np.final_text.as_str(),
                                            original_text: np.original_text.as_str(),
                                            has_math: np.has_math,
                                            has_citations: np.has_citations,
                                            has_drawings: np.has_drawings,
                                        })?;
                                    }
                                }
                            } else {
                                st.pending_nested.push(PendingStreamPara {
                                    index: p.index,
                                    start: p.start,
                                    end: ev_end,
                                    in_table: p.in_table,
                                    style: p.has_style.then(|| p.style.clone()),
                                    final_text: p.final_text.clone(),
                                    original_text: p.original_text.clone(),
                                    has_math: p.has_math,
                                    has_citations: p.has_citations,
                                    has_drawings: p.has_drawings,
                                });
                                if st.spare_para.is_none() {
                                    st.spare_para = Some(p);
                                }
                            }
                        }
                    }
                    "w:tbl" => st.tbl_depth = st.tbl_depth.saturating_sub(1),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(())
}

/// Performs a single-pass streaming literal search across `<w:p>` paragraphs without building
/// a full `DocumentIndex`, preserving exact `p0, p1, ...` indices and table/style metadata.
pub fn search_paragraphs_streaming(
    xml_bytes: &[u8],
    needle: &str,
    case_sensitive: bool,
) -> Result<Vec<StreamingSearchHit>, SpanError> {
    let needle_lower = if case_sensitive {
        String::new()
    } else {
        needle.to_lowercase()
    };
    let mut hits = Vec::new();
    scan_paragraphs_streaming(xml_bytes, |p| {
        let matched = if case_sensitive {
            p.final_text.contains(needle)
        } else {
            p.final_text.to_lowercase().contains(&needle_lower)
        };
        if matched {
            hits.push(StreamingSearchHit {
                para_idx: p.index,
                in_table: p.in_table,
                style: p.style.map(str::to_string),
                text: p.final_text.to_string(),
            });
        }
        Ok(())
    })?;
    hits.sort_by_key(|h| h.para_idx);
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocumentIndex;

    #[test]
    fn document_stats_scan_streaming_matches_document_index_counts() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14">"#,
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Title </w:t></w:r><w:ins w:id="3" w:author="Alice"><w:r><w:t>added</w:t></w:r></w:ins><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:r><m:t>y</m:t></m:r></m:oMath></m:oMathPara></w:p>"#,
            r#"<w:p><w:del w:id="4" w:author="Bob"><w:r><w:delText>old</w:delText></w:r></w:del><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF A </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>A</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><w:txbxContent><w:p><w:r><w:t>Box</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:p><w:del w:id="99" w:author="Ghost"><w:r><w:delText>ghost</w:delText></w:r></w:del></w:p></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let stats = DocumentStats::scan_streaming(doc.as_bytes()).unwrap();

        assert_eq!(stats.namespaces_count, idx.namespaces.len());
        assert_eq!(stats.mc_ignorable_count, idx.mc_ignorable.len());
        assert_eq!(stats.ignorable_ok, idx.ignorable_ok);
        assert_eq!(
            stats.missing_ignorable_prefixes,
            idx.missing_ignorable_prefixes
        );
        assert_eq!(stats.paragraphs, idx.paragraphs.len());
        assert_eq!(stats.tables, idx.tables.len());
        assert_eq!(stats.drawings, idx.drawing_count);
        assert_eq!(
            stats.inline_omath,
            idx.math_spans.iter().filter(|m| !m.is_display).count()
        );
        assert_eq!(
            stats.display_omath_para,
            idx.math_spans.iter().filter(|m| m.is_display).count()
        );
        assert_eq!(stats.math_blocks, idx.math_spans.len());
        assert_eq!(stats.ins_count, idx.revision_stats.ins_count);
        assert_eq!(stats.del_count, idx.revision_stats.del_count);
        assert_eq!(stats.revision_max_id, idx.revision_stats.max_id);
        assert_eq!(stats.revision_authors, idx.revision_stats.authors);
        assert_eq!(stats.comment_refs, idx.comment_refs.len());
        assert_eq!(stats.fields, idx.fields.len());

        let hits = search_paragraphs_streaming(doc.as_bytes(), "Box", true).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].para_idx, 4);
        assert_eq!(hits[0].text, "Box");
    }

    #[test]
    fn scan_paragraphs_streaming_decodes_inline_symbols_and_empty_fld_simple() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>非</w:t><w:noBreakHyphen/><w:t>断行</w:t><w:sym w:font="Symbol" w:char="F061"/><w:t> </w:t><w:sym w:font="Symbol" w:char="F0B1"></w:sym><w:t> 1</w:t></w:r><w:ins w:id="1" w:author="Ed"><w:r><w:sym w:font="Symbol" w:char="F044"/><w:noBreakHyphen/><w:t>T</w:t></w:r></w:ins><w:del w:id="2" w:author="Ed"><w:r><w:t>old</w:t><w:noBreakHyphen/><w:sym w:font="Symbol" w:char="F061"/></w:r></w:del></w:p>"#,
            r#"<w:p><w:r><w:t>Empty field </w:t></w:r><w:fldSimple w:instr=" PAGE "/></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let mut streamed = Vec::new();
        scan_paragraphs_streaming(doc.as_bytes(), |p| {
            streamed.push((
                p.index,
                p.final_text.to_string(),
                p.original_text.to_string(),
                p.has_citations,
            ));
            Ok(())
        })
        .unwrap();

        assert_eq!(streamed.len(), idx.paragraphs.len());
        for (sp, dp) in streamed.iter().zip(idx.paragraphs.iter()) {
            assert_eq!(sp.0, dp.index);
            assert_eq!(sp.1, dp.final_text);
            assert_eq!(sp.2, dp.original_text);
            assert_eq!(sp.3, dp.has_citations);
        }
        assert!(streamed[0].1.contains('\u{2011}'));
        assert!(streamed[0].1.contains('\u{03B1}'));
        assert!(streamed[0].1.contains('\u{00B1}'));
        assert!(streamed[0].1.contains('\u{0394}'));
        assert!(streamed[1].3);
    }

    #[test]
    fn streaming_and_monolithic_document_index_match_on_ppr_tabs_and_inline_tabs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:tabs><w:tab w:val="right" w:pos="9000"/><w:tab w:val="center" w:pos="4500"></w:tab></w:tabs></w:pPr><w:r><w:t>No phantom tab</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr></w:pPrChange><w:tabs><w:tab w:val="right" w:pos="9000"/></w:tabs></w:pPr><w:r><w:tab/></w:r><w:r><w:t>Real tab</w:t></w:r><w:r><w:tab></w:tab></w:r><w:r><w:t>End</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr/><w:r><w:tab/></w:r><w:r><w:t>After self-closing pPr</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pPrChange w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr><w:r><w:tab/></w:r><w:r><w:t>After empty snapshot pPr</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let mut streamed = Vec::new();
        scan_paragraphs_streaming(doc.as_bytes(), |p| {
            streamed.push((
                p.index,
                p.final_text.to_string(),
                p.original_text.to_string(),
            ));
            Ok(())
        })
        .unwrap();

        assert_eq!(streamed.len(), idx.paragraphs.len());
        for (sp, dp) in streamed.iter().zip(idx.paragraphs.iter()) {
            assert_eq!(sp.0, dp.index);
            assert_eq!(sp.1, dp.final_text);
            assert_eq!(sp.2, dp.original_text);
        }
        assert_eq!(streamed[0].1, "No phantom tab");
        assert_eq!(streamed[1].1, "\tReal tab\tEnd");
        assert_eq!(streamed[2].1, "\tAfter self-closing pPr");
        assert_eq!(streamed[3].1, "\tAfter empty snapshot pPr");
    }
}
