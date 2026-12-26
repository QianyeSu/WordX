use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::SpanError;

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
                if let Ok(n) = attr.value.parse::<u64>() {
                    stats.revision_max_id = stats.revision_max_id.max(n);
                }
            }
            "w:author" => {
                push_unique_str(&mut stats.revision_authors, attr.value.to_string());
            }
            _ => {}
        }
    }
}

fn is_root_part_tag(qname: &str) -> bool {
    matches!(
        qname,
        "w:document" | "w:hdr" | "w:ftr" | "w:footnotes" | "w:endnotes" | "w:comments"
    )
}

#[inline]
fn collect_root_part_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    namespaces: &mut Vec<String>,
    mc_ignorable: &mut Vec<String>,
) {
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        let v = attr.value.as_ref();
        if let Some(prefix) = k.strip_prefix("xmlns:") {
            namespaces.push(prefix.to_string());
        } else if k == "xmlns" {
            namespaces.push(String::new());
        } else if k == "mc:Ignorable" {
            mc_ignorable.extend(v.split_whitespace().map(str::to_string));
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
        "w:fldSimple" => stats.simple_fields += 1,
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
            for attr in e.attributes().flatten() {
                if attr.key.as_ref() == "w:fldCharType" && attr.value.as_ref() == "begin" {
                    stats.fields += 1;
                }
            }
        }
        _ => {}
    }
}

impl DocumentStats {
    /// Streams raw OOXML bytes (`word/document.xml`, `word/comments.xml`, header/footer, etc.)
    /// in a single forward pass using a tiny reusable byte buffer without constructing `DocumentIndex`.
    pub fn scan_streaming(xml_bytes: &[u8]) -> Result<Self, SpanError> {
        let mut reader = Reader::from_reader(xml_bytes);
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
                        "w:comment" => stats.comments_count += 1,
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
                        "w:commentReference" => stats.comment_refs += 1,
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

#[inline]
fn handle_stream_inline_char_tag(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    p_stack: &mut [ActiveStreamPara],
    ins_depth: usize,
    del_depth: usize,
) -> bool {
    match qname {
        "w:tab" => {
            if let Some(p) = p_stack.last_mut()
                && p.ppr_depth == 0
            {
                p.push_inline_char('\t', ins_depth, del_depth);
            }
            true
        }
        "w:noBreakHyphen" => {
            if let Some(p) = p_stack.last_mut() {
                p.push_inline_char('\u{2011}', ins_depth, del_depth);
            }
            true
        }
        "w:sym" => {
            if let Some(ch) = crate::index::decode_w_sym_elem(e)
                && let Some(p) = p_stack.last_mut()
            {
                p.push_inline_char(ch, ins_depth, del_depth);
            }
            true
        }
        _ => false,
    }
}

/// Streams `<w:p>` elements over `xml_bytes` in a single zero-copy pass (skipping `<mc:Fallback>`),
/// invoking `visitor` for each paragraph without storing a `DocumentIndex`.
pub fn scan_paragraphs_streaming<F>(xml_bytes: &[u8], mut visitor: F) -> Result<(), SpanError>
where
    F: FnMut(StreamedPara<'_>) -> Result<(), SpanError>,
{
    let xml = std::str::from_utf8(xml_bytes).map_err(|e| SpanError::XmlParse {
        offset: e.valid_up_to(),
        detail: e.to_string(),
    })?;

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut p_stack: Vec<ActiveStreamPara> = Vec::with_capacity(2);
    let mut spare_para: Option<ActiveStreamPara> = Some(ActiveStreamPara::default());
    let mut sdt_citation_stack: Vec<bool> = Vec::new();
    let mut tbl_depth = 0usize;
    let mut ins_depth = 0usize;
    let mut del_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut next_para_idx = 0usize;
    let mut in_text = false;
    let mut in_del_text = false;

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
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }

                match qname {
                    "w:tbl" => tbl_depth += 1,
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        let mut p = spare_para.take().unwrap_or_default();
                        p.reset(idx, ev_start, tbl_depth > 0);
                        p_stack.push(p);
                    }
                    "w:pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.ppr_depth += 1;
                        }
                    }
                    "w:ins" | "w:moveTo" => ins_depth += 1,
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:t" => in_text = true,
                    "w:delText" => in_del_text = true,
                    "w:fldSimple" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.has_citations = true;
                        }
                    }
                    "w:fldChar" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:fldCharType"
                                && attr.value.as_ref() == "begin"
                            {
                                if let Some(p) = p_stack.last_mut() {
                                    p.has_citations = true;
                                }
                            }
                        }
                    }
                    "w:sdt" => sdt_citation_stack.push(false),
                    "m:oMath" | "m:oMathPara" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.has_math = true;
                        }
                    }
                    "w:drawing" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.has_drawings = true;
                        }
                    }
                    _ => {
                        handle_stream_inline_char_tag(qname, e, &mut p_stack, ins_depth, del_depth);
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                match qname {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        visitor(StreamedPara {
                            index: idx,
                            in_table: tbl_depth > 0,
                            style: None,
                            para_xml: &xml[ev_start..ev_end],
                            final_text: "",
                            original_text: "",
                            has_math: false,
                            has_citations: false,
                            has_drawings: false,
                        })?;
                    }
                    "w:pStyle" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.ppr_depth == 1 && !p.has_style {
                                for attr in e.attributes().flatten() {
                                    if attr.key.as_ref() == "w:val" {
                                        p.style = attr.value.to_string();
                                        p.has_style = true;
                                    }
                                }
                            }
                        }
                    }
                    "w:fldSimple" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.has_citations = true;
                        }
                    }
                    "w:fldChar" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:fldCharType"
                                && attr.value.as_ref() == "begin"
                            {
                                if let Some(p) = p_stack.last_mut() {
                                    p.has_citations = true;
                                }
                            }
                        }
                    }
                    "w:tag" => {
                        if let Some(is_cit) = sdt_citation_stack.last_mut() {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "w:val" {
                                    let v = attr.value.as_ref();
                                    if v.contains("MENDELEY")
                                        || v.contains("ZOTERO")
                                        || v.contains("CITATION")
                                    {
                                        *is_cit = true;
                                    }
                                }
                            }
                        }
                    }
                    "w:br" | "w:cr" => {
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
                    _ => {
                        handle_stream_inline_char_tag(qname, e, &mut p_stack, ins_depth, del_depth);
                    }
                }
            }
            Event::Text(_) | Event::GeneralRef(_)
                if (in_text || in_del_text) && fallback_depth == 0 =>
            {
                let Some(p) = p_stack.last_mut() else {
                    continue;
                };
                let decoded = match &event {
                    Event::Text(e) => e.xml10_content(),
                    Event::GeneralRef(e) => {
                        crate::decode_general_ref(e).map_err(|err| SpanError::XmlParse {
                            offset: ev_start,
                            detail: err.to_string(),
                        })?
                    }
                    _ => unreachable!(),
                };
                let txt = decoded.as_ref();
                if in_del_text {
                    p.original_text.push_str(txt);
                } else if in_text {
                    if del_depth == 0 {
                        p.final_text.push_str(txt);
                    }
                    if ins_depth == 0 {
                        p.original_text.push_str(txt);
                    }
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
                    "w:t" => in_text = false,
                    "w:delText" => in_del_text = false,
                    "w:pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.ppr_depth = p.ppr_depth.saturating_sub(1);
                        }
                    }
                    "w:ins" | "w:moveTo" => ins_depth = ins_depth.saturating_sub(1),
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "w:sdt" => {
                        if sdt_citation_stack.pop() == Some(true) {
                            if let Some(p) = p_stack.last_mut() {
                                p.has_citations = true;
                            }
                        }
                    }
                    "w:p" => {
                        if let Some(p) = p_stack.pop() {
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
                            if spare_para.is_none() {
                                spare_para = Some(p);
                            }
                            res?;
                        }
                    }
                    "w:tbl" => tbl_depth = tbl_depth.saturating_sub(1),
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
