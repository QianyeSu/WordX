use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, SpanError};

/// Classification of a protected non-editable barrier inside a paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierKind {
    Math,
    Field,
    Other,
}

/// A contiguous protected barrier span inside a paragraph (`para_span`) that
/// never overlaps any editable run from [`extract_editable_clusters_with_opts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedBarrier {
    pub span: ByteSpan,
    pub kind: BarrierKind,
    pub visible_text: String,
}

/// Metadata about an enclosing `<w:ins ...>...</w:ins>` wrapper around editable runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsWrapperInfo {
    pub ins_span: ByteSpan,
    pub open_tag: String,
}

/// A single normal text `<w:r>` run eligible for surgical text replacement.
#[derive(Debug, Clone)]
pub struct EditableRun {
    pub run_span: ByteSpan,
    pub text: String,
    pub rpr_xml: Option<String>,
    pub ins_wrapper: Option<InsWrapperInfo>,
}

/// Contiguous editable runs sharing the same revision context, never crossing
/// protected barriers (Zotero/EndNote fields, `<m:oMath>`, `<w:del>`, figures, tabs).
#[derive(Debug, Clone)]
pub struct EditableCluster {
    pub runs: Vec<EditableRun>,
    pub combined_text: String,
    pub ins_wrapper: Option<InsWrapperInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FldCharKind {
    Begin,
    Separate,
    End,
}

#[inline]
fn validate_para_span<'a>(doc_xml: &'a str, para_span: ByteSpan) -> Result<&'a str, SpanError> {
    if para_span.end > doc_xml.len()
        || para_span.start > para_span.end
        || !doc_xml.is_char_boundary(para_span.start)
        || !doc_xml.is_char_boundary(para_span.end)
    {
        return Err(SpanError::InvalidSpan {
            start: para_span.start,
            end: para_span.end,
            len: doc_xml.len(),
        });
    }
    Ok(para_span.slice(doc_xml))
}

#[inline]
fn elem_has_citation_tag(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val" {
            let v = attr.value.to_ascii_uppercase();
            if v.contains("MENDELEY") || v.contains("ZOTERO") || v.contains("CITATION") {
                return true;
            }
        }
    }
    false
}

#[inline]
fn decode_inline_text_event<'a>(
    ev: &'a Event<'a>,
    abs_offset: usize,
) -> Result<Option<std::borrow::Cow<'a, str>>, SpanError> {
    match ev {
        Event::Text(e) => Ok(Some(e.xml10_content())),
        Event::CData(e) => Ok(Some(std::borrow::Cow::Borrowed(e.as_ref()))),
        Event::GeneralRef(e) => {
            crate::decode_general_ref(e)
                .map(Some)
                .map_err(|err| SpanError::XmlParse {
                    offset: abs_offset,
                    detail: err.to_string(),
                })
        }
        _ => Ok(None),
    }
}

#[inline]
fn parse_fld_char_kind(e: &quick_xml::events::BytesStart<'_>) -> Option<FldCharKind> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:fldCharType" {
            return match attr.value.as_ref() {
                "begin" => Some(FldCharKind::Begin),
                "separate" => Some(FldCharKind::Separate),
                "end" => Some(FldCharKind::End),
                _ => None,
            };
        }
    }
    None
}

#[derive(Debug, Default)]
struct PrefixFieldScope {
    cf_sep_stack: Vec<bool>,
    ppr_depth: usize,
    del_depth: usize,
}

/// Tracks active complex field separator stacks (`begin`..`end`) isolated per
/// `<w:txbxContent>` scope while ignoring `<w:pPr>`, `<w:del>`, and `<w:moveFrom>`
/// subtrees. Callers are responsible for skipping `<mc:Fallback>` subtrees.
#[derive(Debug)]
pub(crate) struct ComplexFieldScopeTracker {
    scopes: Vec<PrefixFieldScope>,
}

impl ComplexFieldScopeTracker {
    pub(crate) fn new() -> Self {
        Self {
            scopes: vec![PrefixFieldScope::default()],
        }
    }

    #[inline]
    pub(crate) fn current_stack(&self) -> &[bool] {
        self.scopes
            .last()
            .map_or(&[], |s| s.cf_sep_stack.as_slice())
    }

    #[inline]
    pub(crate) fn handle_start(&mut self, qname: &str, e: &quick_xml::events::BytesStart<'_>) {
        match qname {
            "w:txbxContent" => self.scopes.push(PrefixFieldScope::default()),
            "w:pPr" => {
                if let Some(s) = self.scopes.last_mut() {
                    s.ppr_depth += 1;
                }
            }
            "w:del" | "w:moveFrom" => {
                if let Some(s) = self.scopes.last_mut()
                    && s.ppr_depth == 0
                {
                    s.del_depth += 1;
                }
            }
            "w:fldChar" => self.handle_fld_char(e),
            _ => {}
        }
    }

    #[inline]
    pub(crate) fn handle_empty(&mut self, qname: &str, e: &quick_xml::events::BytesStart<'_>) {
        if qname == "w:fldChar" {
            self.handle_fld_char(e);
        }
    }

    #[inline]
    pub(crate) fn handle_end(&mut self, qname: &str) {
        match qname {
            "w:txbxContent" => {
                if self.scopes.len() > 1 {
                    self.scopes.pop();
                }
            }
            "w:pPr" => {
                if let Some(s) = self.scopes.last_mut() {
                    s.ppr_depth = s.ppr_depth.saturating_sub(1);
                }
            }
            "w:del" | "w:moveFrom" => {
                if let Some(s) = self.scopes.last_mut()
                    && s.ppr_depth == 0
                {
                    s.del_depth = s.del_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn handle_fld_char(&mut self, e: &quick_xml::events::BytesStart<'_>) {
        if let Some(s) = self.scopes.last_mut()
            && s.ppr_depth == 0
            && s.del_depth == 0
        {
            match parse_fld_char_kind(e) {
                Some(FldCharKind::Begin) => s.cf_sep_stack.push(false),
                Some(FldCharKind::Separate) => {
                    if let Some(top) = s.cf_sep_stack.last_mut() {
                        *top = true;
                    }
                }
                Some(FldCharKind::End) => {
                    s.cf_sep_stack.pop();
                }
                None => {}
            }
        }
    }

    pub(crate) fn into_current_stack(mut self) -> Vec<bool> {
        self.scopes
            .pop()
            .map(|s| s.cf_sep_stack)
            .unwrap_or_default()
    }
}

fn scan_complex_fields_slice(
    xml_slice: &str,
    base_offset: usize,
    record_paragraphs: bool,
) -> Result<(Vec<bool>, Vec<(usize, Vec<bool>)>), SpanError> {
    if !xml_slice.contains("fldChar") {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut reader = Reader::from_str(xml_slice);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut tracker = ComplexFieldScopeTracker::new();
    let mut per_para: Vec<(usize, Vec<bool>)> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let abs_offset = base_offset + ev_start;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: abs_offset,
            detail: e.to_string(),
        })?;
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
                tracker.handle_start(qname, e);
                if record_paragraphs && qname == "w:p" {
                    let incoming = tracker.current_stack();
                    if !incoming.is_empty() {
                        per_para.push((abs_offset, incoming.to_vec()));
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                tracker.handle_empty(e.name().as_ref(), e);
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
                tracker.handle_end(qname);
            }
            _ => {}
        }
    }

    Ok((tracker.into_current_stack(), per_para))
}

#[cfg(test)]
thread_local! {
    static PREFIX_COMPLEX_FIELD_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EDITABLE_CLUSTER_XML_BYTES_SCANNED: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Scans `doc_xml[..para_start]` to recover any open complex field stack (`begin`..`end`)
/// crossing into `para_span` from earlier paragraphs, ignoring `<mc:Fallback>` and
/// isolating `<w:txbxContent>` scopes.
fn scan_incoming_complex_fields(doc_xml: &str, para_start: usize) -> Result<Vec<bool>, SpanError> {
    #[cfg(test)]
    PREFIX_COMPLEX_FIELD_SCANS.with(|c| c.set(c.get() + 1));

    if para_start > doc_xml.len() || !doc_xml.is_char_boundary(para_start) {
        return Err(SpanError::InvalidSpan {
            start: para_start,
            end: para_start,
            len: doc_xml.len(),
        });
    }
    scan_complex_fields_slice(&doc_xml[..para_start], 0, false).map(|(stack, _)| stack)
}

/// Scans `container_span` (such as a `<w:txbxContent>` container inside `<mc:Fallback>`
/// or standalone VML `<v:textbox>`) in a single forward pass to record non-empty incoming
/// complex field separator stacks (`begin`..`end`) at each `<w:p>` opening tag.
///
/// Returns an empty vector immediately when `container_span` does not contain `"fldChar"`.
/// Returned `(para_start, stack)` entries are sorted in ascending `para_start` byte order.
pub fn scan_container_incoming_complex_fields(
    doc_xml: &str,
    container_span: ByteSpan,
) -> Result<Vec<(usize, Vec<bool>)>, SpanError> {
    let container_xml = validate_para_span(doc_xml, container_span)?;
    scan_complex_fields_slice(container_xml, container_span.start, true)
        .map(|(_, per_para)| per_para)
}

/// Extracts contiguous editable run clusters inside `para_span` with absolute
/// byte offsets into `doc_xml`, skipping `<w:sdt>` content controls.
///
/// Spell-check/proofing markers (`<w:proofErr/>`, `<w:noProof/>`) do not break
/// clusters so split words remain contiguous for text matching and replacement,
/// while `<mc:Fallback>` branches are skipped.
pub fn extract_editable_clusters(
    doc_xml: &str,
    para_span: ByteSpan,
) -> Result<Vec<EditableCluster>, SpanError> {
    extract_editable_clusters_with_opts(doc_xml, para_span, false)
}

/// Extracts contiguous editable run clusters inside `para_span` with optional
/// inclusion of non-citation `<w:sdtContent>` runs when `include_sdt` is `true`.
pub fn extract_editable_clusters_with_opts(
    doc_xml: &str,
    para_span: ByteSpan,
    include_sdt: bool,
) -> Result<Vec<EditableCluster>, SpanError> {
    let _ = validate_para_span(doc_xml, para_span)?;
    let incoming = scan_incoming_complex_fields(doc_xml, para_span.start)?;
    extract_editable_clusters_with_context(doc_xml, para_span, include_sdt, &incoming)
}

/// Extracts contiguous editable run clusters inside `para_span` using a
/// precomputed incoming complex field separator stack (such as from
/// [`crate::DocumentIndex::incoming_complex_fields`]), avoiding prefix XML rescans.
pub fn extract_editable_clusters_with_context(
    doc_xml: &str,
    para_span: ByteSpan,
    include_sdt: bool,
    incoming_complex_fields: &[bool],
) -> Result<Vec<EditableCluster>, SpanError> {
    let base = para_span.start;
    let para_xml = validate_para_span(doc_xml, para_span)?;
    #[cfg(test)]
    EDITABLE_CLUSTER_XML_BYTES_SCANNED.with(|c| c.set(c.get() + para_xml.len()));
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut clusters: Vec<EditableCluster> = Vec::new();
    let mut cur_runs: Vec<EditableRun> = Vec::new();
    type InsFrame = (usize, String, Vec<usize>); // (abs_start, open_tag, cluster_indices)
    let mut ins_stack: Vec<Option<InsFrame>> = Vec::new();

    let mut p_depth = 0usize;
    let mut del_depth = 0usize;
    let mut math_depth = 0usize;
    let mut sdt_depth = 0usize;
    let mut sdt_pr_depth = 0usize;
    let mut sdt_citation_stack: Vec<bool> = Vec::new();
    let mut fld_simple_depth = 0usize;
    let mut embedded_depth = 0usize;
    let mut complex_field_depth = incoming_complex_fields.len();
    let mut ppr_depth = 0usize;
    let mut fallback_depth = 0usize;

    let sdt_allows_edit = |sdt_depth: usize, sdt_pr_depth: usize, cites: &[bool]| -> bool {
        sdt_depth == 0 || (include_sdt && sdt_pr_depth == 0 && !cites.iter().any(|&c| c))
    };

    struct ActiveRun {
        abs_start: usize,
        rpr_start: Option<usize>,
        rpr_depth: usize,
        rpr_change_depth: usize,
        nested_run_depth: usize,
        rpr_xml: Option<String>,
        text: String,
        has_wt: bool,
        wt_count: usize,
        has_barrier: bool,
    }
    let mut active_run: Option<ActiveRun> = None;
    let mut in_wt = false;

    let flush_cluster = |clusters: &mut Vec<EditableCluster>,
                         cur_runs: &mut Vec<EditableRun>,
                         ins_stack: &mut Vec<Option<InsFrame>>| {
        if cur_runs.is_empty() {
            return;
        }
        let combined_text: String = cur_runs.iter().map(|r| r.text.as_str()).collect();
        let wrapper = ins_stack
            .last()
            .and_then(|frame| frame.as_ref())
            .map(|(s, tag, _)| InsWrapperInfo {
                ins_span: ByteSpan { start: *s, end: *s },
                open_tag: tag.clone(),
            });
        let idx = clusters.len();
        clusters.push(EditableCluster {
            runs: std::mem::take(cur_runs),
            combined_text,
            ins_wrapper: wrapper,
        });
        if let Some(Some((_, _, indices))) = ins_stack.last_mut() {
            indices.push(idx);
        }
    };

    let handle_fld_char = |e: &quick_xml::events::BytesStart<'_>,
                           track_fld_depth: bool,
                           active_run: &mut Option<ActiveRun>,
                           complex_field_depth: &mut usize,
                           clusters: &mut Vec<EditableCluster>,
                           cur_runs: &mut Vec<EditableRun>,
                           ins_stack: &mut Vec<Option<InsFrame>>| {
        if let Some(r) = active_run.as_mut() {
            r.has_barrier = true;
        }
        if track_fld_depth {
            match parse_fld_char_kind(e) {
                Some(FldCharKind::Begin) => {
                    flush_cluster(clusters, cur_runs, ins_stack);
                    *complex_field_depth += 1;
                }
                Some(FldCharKind::End) => {
                    flush_cluster(clusters, cur_runs, ins_stack);
                    *complex_field_depth = complex_field_depth.saturating_sub(1);
                }
                Some(FldCharKind::Separate) | None => {
                    if active_run.is_none() {
                        flush_cluster(clusters, cur_runs, ins_stack);
                    }
                }
            }
        }
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: base + ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;

        let in_rpr = active_run.as_ref().is_some_and(|r| r.rpr_depth > 0);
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
                match qn.as_ref() {
                    "w:proofErr" | "w:noProof" => {}
                    "w:p" => {
                        p_depth += 1;
                    }
                    "w:pPr" if p_depth == 1 && embedded_depth == 0 => {
                        ppr_depth += 1;
                    }
                    "w:del" | "w:moveFrom"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        del_depth += 1;
                    }
                    "w:hyperlink"
                    | "w:moveTo"
                    | "w:smartTag"
                    | "w:customXml"
                    | "mc:AlternateContent"
                    | "mc:Choice"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        ins_stack.push(None);
                    }
                    "m:oMath" | "m:oMathPara"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        math_depth += 1;
                    }
                    "w:sdt"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        sdt_depth += 1;
                        sdt_citation_stack.push(false);
                        ins_stack.push(None);
                    }
                    "w:sdtPr" | "w:sdtEndPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        sdt_pr_depth += 1;
                    }
                    "w:tag" if sdt_pr_depth > 0 && embedded_depth == 0 => {
                        if elem_has_citation_tag(e)
                            && let Some(last) = sdt_citation_stack.last_mut()
                        {
                            *last = true;
                        }
                    }
                    "w:fldSimple"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        fld_simple_depth += 1;
                    }
                    "w:drawing" | "w:pict" | "w:object"
                        if p_depth == 1 && ppr_depth == 0 && sdt_pr_depth == 0 && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        embedded_depth += 1;
                    }
                    "w:ins"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        let editable = active_run.is_none()
                            && del_depth == 0
                            && math_depth == 0
                            && sdt_allows_edit(sdt_depth, sdt_pr_depth, &sdt_citation_stack)
                            && fld_simple_depth == 0
                            && complex_field_depth == 0;
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        if editable {
                            ins_stack.push(Some((
                                base + ev_start,
                                para_xml[ev_start..ev_end].to_string(),
                                Vec::new(),
                            )));
                        } else {
                            ins_stack.push(None);
                        }
                    }
                    "w:r"
                        if p_depth == 1
                            && ppr_depth == 0
                            && del_depth == 0
                            && math_depth == 0
                            && sdt_allows_edit(sdt_depth, sdt_pr_depth, &sdt_citation_stack)
                            && fld_simple_depth == 0
                            && embedded_depth == 0 =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                            r.nested_run_depth += 1;
                        } else {
                            active_run = Some(ActiveRun {
                                abs_start: base + ev_start,
                                rpr_start: None,
                                rpr_depth: 0,
                                rpr_change_depth: 0,
                                nested_run_depth: 0,
                                rpr_xml: None,
                                text: String::new(),
                                has_wt: false,
                                wt_count: 0,
                                has_barrier: false,
                            });
                        }
                    }
                    "w:rPrChange" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.rpr_change_depth += 1;
                        }
                    }
                    "w:rPr" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut()
                            && r.rpr_change_depth == 0
                        {
                            if r.rpr_depth == 0 {
                                r.rpr_start = Some(ev_start);
                            }
                            r.rpr_depth += 1;
                        }
                    }
                    "w:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_wt = true;
                            r.wt_count += 1;
                            in_wt = true;
                        }
                    }
                    "w:fldChar"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        handle_fld_char(
                            e,
                            del_depth == 0 && math_depth == 0 && fld_simple_depth == 0,
                            &mut active_run,
                            &mut complex_field_depth,
                            &mut clusters,
                            &mut cur_runs,
                            &mut ins_stack,
                        );
                    }
                    "w:instrText"
                    | "w:tab"
                    | "w:br"
                    | "w:cr"
                    | "w:ptab"
                    | "w:noBreakHyphen"
                    | "w:softHyphen"
                    | "w:sym"
                    | "w:commentReference"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:footnoteRef"
                    | "w:endnoteRef"
                    | "w:commentRangeStart"
                    | "w:commentRangeEnd"
                    | "w:bookmarkStart"
                    | "w:bookmarkEnd"
                    | "w:moveFromRangeStart"
                    | "w:moveFromRangeEnd"
                    | "w:moveToRangeStart"
                    | "w:moveToRangeEnd"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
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
                if p_depth == 1 && ppr_depth == 0 {
                    match qn.as_ref() {
                        "w:drawing" | "w:pict" | "w:object" if sdt_pr_depth == 0 && !in_rpr => {
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                            }
                        }
                        "w:tag" if sdt_pr_depth > 0 && embedded_depth == 0 => {
                            if elem_has_citation_tag(e)
                                && let Some(last) = sdt_citation_stack.last_mut()
                            {
                                *last = true;
                            }
                        }
                        "w:proofErr" | "w:noProof" => {}
                        "w:rPr" if embedded_depth == 0 => {
                            if let Some(r) = active_run.as_mut()
                                && r.rpr_change_depth == 0
                                && r.rpr_depth == 0
                            {
                                r.rpr_xml = Some(para_xml[ev_start..ev_end].to_string());
                            }
                        }
                        "w:t" if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr => {
                            if let Some(r) = active_run.as_mut() {
                                r.has_wt = true;
                                r.wt_count += 1;
                            }
                        }
                        "w:fldChar" if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr => {
                            handle_fld_char(
                                e,
                                del_depth == 0 && math_depth == 0 && fld_simple_depth == 0,
                                &mut active_run,
                                &mut complex_field_depth,
                                &mut clusters,
                                &mut cur_runs,
                                &mut ins_stack,
                            );
                        }
                        "w:tab"
                        | "w:br"
                        | "w:cr"
                        | "w:ptab"
                        | "w:noBreakHyphen"
                        | "w:softHyphen"
                        | "w:sym"
                        | "w:commentReference"
                        | "w:commentRangeStart"
                        | "w:commentRangeEnd"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:footnoteRef"
                        | "w:endnoteRef"
                        | "w:bookmarkStart"
                        | "w:bookmarkEnd"
                        | "w:moveFromRangeStart"
                        | "w:moveFromRangeEnd"
                        | "w:moveToRangeStart"
                        | "w:moveToRangeEnd"
                        | "w:fldSimple"
                        | "w:del"
                        | "w:moveFrom"
                        | "w:hyperlink"
                        | "w:moveTo"
                        | "w:sdt"
                        | "w:smartTag"
                        | "w:customXml"
                        | "mc:AlternateContent"
                        | "mc:Choice"
                        | "m:oMath"
                        | "m:oMathPara"
                            if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr =>
                        {
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)
                if fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && sdt_pr_depth == 0
                    && embedded_depth == 0 =>
            {
                let needs_decode = in_wt || matches!(ev, Event::GeneralRef(_));
                if needs_decode
                    && let Some(decoded) = decode_inline_text_event(&ev, base + ev_start)?
                    && in_wt
                    && let Some(r) = active_run.as_mut()
                {
                    r.text.push_str(decoded.as_ref());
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
                match qn.as_ref() {
                    "w:p" => {
                        if p_depth == 1 {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        p_depth = p_depth.saturating_sub(1);
                    }
                    "w:pPr" if p_depth == 1 && embedded_depth == 0 => {
                        ppr_depth = ppr_depth.saturating_sub(1);
                    }
                    "w:del" | "w:moveFrom"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:hyperlink"
                    | "w:moveTo"
                    | "w:smartTag"
                    | "w:customXml"
                    | "mc:AlternateContent"
                    | "mc:Choice"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if active_run.is_none() {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        ins_stack.pop();
                    }
                    "m:oMath" | "m:oMathPara"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        math_depth = math_depth.saturating_sub(1);
                    }
                    "w:sdtPr" | "w:sdtEndPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        sdt_pr_depth = sdt_pr_depth.saturating_sub(1);
                    }
                    "w:sdt"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if active_run.is_none() {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        sdt_depth = sdt_depth.saturating_sub(1);
                        sdt_citation_stack.pop();
                        ins_stack.pop();
                    }
                    "w:fldSimple"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        fld_simple_depth = fld_simple_depth.saturating_sub(1);
                    }
                    "w:drawing" | "w:pict" | "w:object"
                        if p_depth == 1 && ppr_depth == 0 && sdt_pr_depth == 0 && !in_rpr =>
                    {
                        embedded_depth = embedded_depth.saturating_sub(1);
                    }
                    "w:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_wt = false;
                    }
                    "w:rPrChange" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.rpr_change_depth = r.rpr_change_depth.saturating_sub(1);
                        }
                    }
                    "w:rPr" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut()
                            && r.rpr_change_depth == 0
                            && r.rpr_depth > 0
                        {
                            r.rpr_depth -= 1;
                            if r.rpr_depth == 0
                                && let Some(rs) = r.rpr_start.take()
                            {
                                r.rpr_xml = Some(para_xml[rs..ev_end].to_string());
                            }
                        }
                    }
                    "w:r" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut()
                            && r.nested_run_depth > 0
                        {
                            r.nested_run_depth -= 1;
                        } else if let Some(r) = active_run.take() {
                            if complex_field_depth == 0
                                && !r.has_barrier
                                && r.has_wt
                                && r.wt_count == 1
                            {
                                cur_runs.push(EditableRun {
                                    run_span: ByteSpan {
                                        start: r.abs_start,
                                        end: base + ev_end,
                                    },
                                    text: r.text,
                                    rpr_xml: r.rpr_xml,
                                    ins_wrapper: None,
                                });
                            } else {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                            }
                        }
                    }
                    "w:ins"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if active_run.is_none() {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                        }
                        if let Some(Some((abs_start, open_tag, indices))) = ins_stack.pop() {
                            let full_ins = ByteSpan {
                                start: abs_start,
                                end: base + ev_end,
                            };
                            for idx in indices {
                                let info = InsWrapperInfo {
                                    ins_span: full_ins,
                                    open_tag: open_tag.clone(),
                                };
                                for run in &mut clusters[idx].runs {
                                    run.ins_wrapper = Some(info.clone());
                                }
                                clusters[idx].ins_wrapper = Some(info);
                            }
                        }
                    }
                    "w:instrText"
                    | "w:tab"
                    | "w:br"
                    | "w:cr"
                    | "w:ptab"
                    | "w:noBreakHyphen"
                    | "w:softHyphen"
                    | "w:sym"
                    | "w:commentReference"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:footnoteRef"
                    | "w:endnoteRef"
                    | "w:commentRangeStart"
                    | "w:commentRangeEnd"
                    | "w:bookmarkStart"
                    | "w:bookmarkEnd"
                    | "w:moveFromRangeStart"
                    | "w:moveFromRangeEnd"
                    | "w:moveToRangeStart"
                    | "w:moveToRangeEnd"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr
                            && active_run.is_none() =>
                    {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    flush_cluster(&mut clusters, &mut cur_runs, &mut ins_stack);
    Ok(clusters)
}

/// Extracts all protected non-editable barriers inside `para_span` in strictly ascending
/// byte order, capturing exact outer `ByteSpan`s (guaranteed never to overlap any
/// [`EditableRun`] from [`extract_editable_clusters_with_opts`]) and visible display text
/// for math and field barriers.
pub fn extract_protected_barriers_with_opts(
    doc_xml: &str,
    para_span: ByteSpan,
    include_sdt: bool,
) -> Result<Vec<ProtectedBarrier>, SpanError> {
    let _ = validate_para_span(doc_xml, para_span)?;
    let incoming = scan_incoming_complex_fields(doc_xml, para_span.start)?;
    extract_protected_barriers_with_context(doc_xml, para_span, include_sdt, &incoming)
}

/// Extracts all protected non-editable barriers inside `para_span` using a
/// precomputed incoming complex field separator stack (such as from
/// [`crate::DocumentIndex::incoming_complex_fields`]), avoiding prefix XML rescans.
pub fn extract_protected_barriers_with_context(
    doc_xml: &str,
    para_span: ByteSpan,
    include_sdt: bool,
    incoming_complex_fields: &[bool],
) -> Result<Vec<ProtectedBarrier>, SpanError> {
    let base = para_span.start;
    let para_xml = validate_para_span(doc_xml, para_span)?;
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut barriers: Vec<ProtectedBarrier> = Vec::new();

    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut embedded_depth = 0usize;
    let mut del_depth = 0usize;
    let mut math_depth = 0usize;
    let mut fld_simple_depth = 0usize;
    let mut sdt_depth = 0usize;
    let mut sdt_pr_depth = 0usize;

    struct SdtFrame {
        abs_start: usize,
        is_citation: bool,
        in_cf: bool,
        suppressed_by_run: bool,
        tail_start: Option<usize>,
        saw_content_after_cf: bool,
        saved_barriers_len: usize,
        content_started: bool,
        content_end_start: Option<usize>,
        display_text: String,
    }
    let mut sdt_stack: Vec<SdtFrame> = Vec::new();

    #[derive(Debug)]
    enum OuterBarrier {
        Del { start: usize },
        Math { start: usize, text: String },
        FldSimple { start: usize, text: String },
        Embedded { start: usize },
        Marker { start: usize },
    }
    let mut outer: Option<OuterBarrier> = None;

    // Outermost complex field (begin..end) state when not inside another outer barrier.
    let mut cf_sep_stack: Vec<bool> = incoming_complex_fields.to_vec();
    let mut cf_start: Option<usize> = None;
    let mut cf_last_end: Option<usize> = None;
    let mut cf_display = String::new();

    struct ActiveRun {
        abs_start: usize,
        rpr_depth: usize,
        nested_run_depth: usize,
        has_wt: bool,
        wt_count: usize,
        has_barrier: bool,
        pending_open_barrier: Option<(usize, String)>,
    }
    let mut active_run: Option<ActiveRun> = None;

    let mut in_wt = false;
    let mut in_mt = false;
    let mut in_instr = false;

    let sdt_blocks_edit = |sdt_stack: &[SdtFrame]| -> bool {
        sdt_stack
            .iter()
            .any(|s| !s.in_cf && !s.suppressed_by_run && (!include_sdt || s.is_citation))
    };

    let mark_sdt_tail_content = |sdt_stack: &mut [SdtFrame], cf_sep_stack: &[bool]| {
        if cf_sep_stack.is_empty() {
            for f in sdt_stack.iter_mut() {
                if !f.in_cf && f.tail_start.is_some() {
                    f.saw_content_after_cf = true;
                }
            }
        }
    };

    let close_cf_for_sdt_stack =
        |sdt_stack: &mut [SdtFrame], field_end_pos: usize, barriers_len: usize| {
            for f in sdt_stack.iter_mut() {
                if f.in_cf {
                    f.in_cf = false;
                    f.tail_start = Some(field_end_pos);
                    f.saved_barriers_len = barriers_len;
                }
            }
        };

    let push_display_char = |ch: char,
                             outer: &mut Option<OuterBarrier>,
                             cf_sep_stack: &[bool],
                             cf_display: &mut String,
                             sdt_stack: &mut [SdtFrame],
                             del_depth: usize,
                             in_instr: bool| {
        if del_depth > 0 || in_instr {
            return;
        }
        if let Some(OuterBarrier::FldSimple { text, .. }) = outer.as_mut() {
            text.push(ch);
            return;
        }
        if let Some(frame) = sdt_stack
            .iter_mut()
            .find(|s| !s.in_cf && !s.suppressed_by_run && (!include_sdt || s.is_citation))
        {
            frame.display_text.push(ch);
            return;
        }
        if cf_sep_stack.first() == Some(&true) {
            cf_display.push(ch);
        }
    };

    let handle_barrier_fld_char =
        |e: &quick_xml::events::BytesStart<'_>,
         ev_start: usize,
         ev_end: usize,
         active_run: &mut Option<ActiveRun>,
         sdt_stack: &mut Vec<SdtFrame>,
         cf_sep_stack: &mut Vec<bool>,
         cf_start: &mut Option<usize>,
         cf_last_end: &mut Option<usize>,
         cf_display: &mut String,
         barriers: &mut Vec<ProtectedBarrier>| {
            let abs_ev_start = base + ev_start;
            let abs_ev_end = base + ev_end;
            let blocked_by_sdt = sdt_blocks_edit(sdt_stack);
            if let Some(r) = active_run.as_mut() {
                let had_prior_barrier = r.has_barrier;
                r.has_barrier = true;
                match parse_fld_char_kind(e) {
                    Some(FldCharKind::Begin) => {
                        if cf_sep_stack.is_empty() {
                            if let Some((s, vis)) = r.pending_open_barrier.take() {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start: s,
                                        end: abs_ev_start,
                                    },
                                    kind: BarrierKind::Field,
                                    visible_text: vis,
                                });
                                *cf_start = Some(abs_ev_start);
                            } else if had_prior_barrier {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start: r.abs_start,
                                        end: abs_ev_start,
                                    },
                                    kind: BarrierKind::Other,
                                    visible_text: String::new(),
                                });
                                *cf_start = Some(abs_ev_start);
                            } else {
                                *cf_start = Some(r.abs_start);
                            }
                            cf_display.clear();
                        } else {
                            cf_start.get_or_insert(r.abs_start);
                        }
                        cf_sep_stack.push(false);
                    }
                    Some(FldCharKind::Separate) => {
                        if let Some(top) = cf_sep_stack.last_mut() {
                            *top = true;
                            cf_start.get_or_insert(r.abs_start);
                        }
                    }
                    Some(FldCharKind::End) if cf_sep_stack.pop().is_some() => {
                        let start = cf_start.unwrap_or(r.abs_start);
                        if cf_sep_stack.is_empty() {
                            *cf_start = None;
                            *cf_last_end = None;
                            r.pending_open_barrier = Some((start, std::mem::take(cf_display)));
                        } else {
                            *cf_start = Some(start);
                        }
                    }
                    _ => {}
                }
            } else if blocked_by_sdt {
                match parse_fld_char_kind(e) {
                    Some(FldCharKind::Begin) => {
                        cf_sep_stack.push(false);
                    }
                    Some(FldCharKind::Separate) => {
                        if let Some(top) = cf_sep_stack.last_mut() {
                            *top = true;
                        }
                    }
                    Some(FldCharKind::End)
                        if cf_sep_stack.pop().is_some() && cf_sep_stack.is_empty() =>
                    {
                        if sdt_stack.iter().any(|f| f.in_cf) {
                            let start = cf_start.take().unwrap_or(abs_ev_start);
                            *cf_last_end = None;
                            barriers.push(ProtectedBarrier {
                                span: ByteSpan {
                                    start,
                                    end: abs_ev_end,
                                },
                                kind: BarrierKind::Field,
                                visible_text: std::mem::take(cf_display),
                            });
                            close_cf_for_sdt_stack(sdt_stack, abs_ev_end, barriers.len());
                        } else {
                            *cf_start = None;
                            *cf_last_end = None;
                            cf_display.clear();
                        }
                    }
                    _ => {}
                }
            } else {
                match parse_fld_char_kind(e) {
                    Some(FldCharKind::Begin) => {
                        if cf_sep_stack.is_empty() {
                            *cf_start = Some(abs_ev_start);
                            cf_display.clear();
                        } else {
                            cf_start.get_or_insert(abs_ev_start);
                        }
                        *cf_last_end = Some(abs_ev_end);
                        cf_sep_stack.push(false);
                    }
                    Some(FldCharKind::Separate) => {
                        if let Some(top) = cf_sep_stack.last_mut() {
                            *top = true;
                            cf_start.get_or_insert(abs_ev_start);
                            *cf_last_end = Some(abs_ev_end);
                        } else {
                            barriers.push(ProtectedBarrier {
                                span: ByteSpan {
                                    start: abs_ev_start,
                                    end: abs_ev_end,
                                },
                                kind: BarrierKind::Other,
                                visible_text: String::new(),
                            });
                        }
                    }
                    Some(FldCharKind::End) => {
                        if cf_sep_stack.pop().is_some() {
                            let start = cf_start.unwrap_or(abs_ev_start);
                            if cf_sep_stack.is_empty() {
                                *cf_start = None;
                                *cf_last_end = None;
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start,
                                        end: abs_ev_end,
                                    },
                                    kind: BarrierKind::Field,
                                    visible_text: std::mem::take(cf_display),
                                });
                                close_cf_for_sdt_stack(sdt_stack, abs_ev_end, barriers.len());
                            } else {
                                *cf_start = Some(start);
                                *cf_last_end = Some(abs_ev_end);
                            }
                        } else {
                            barriers.push(ProtectedBarrier {
                                span: ByteSpan {
                                    start: abs_ev_start,
                                    end: abs_ev_end,
                                },
                                kind: BarrierKind::Other,
                                visible_text: String::new(),
                            });
                        }
                    }
                    None => {}
                }
            }
        };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: base + ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        let in_rpr = active_run.as_ref().is_some_and(|r| r.rpr_depth > 0);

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
                match qname {
                    "w:proofErr" | "w:noProof" => {}
                    "w:p" => {
                        p_depth += 1;
                    }
                    "w:pPr" if p_depth == 1 && embedded_depth == 0 => {
                        ppr_depth += 1;
                    }
                    "w:rPr" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.rpr_depth += 1;
                        }
                    }
                    "w:del" | "w:moveFrom"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        del_depth += 1;
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                            if cf_sep_stack.is_empty() {
                                outer = Some(OuterBarrier::Del {
                                    start: base + ev_start,
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                    }
                    "m:oMath" | "m:oMathPara"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        math_depth += 1;
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none() && del_depth == 0 && !sdt_blocks_edit(&sdt_stack)
                        {
                            if cf_sep_stack.is_empty() {
                                outer = Some(OuterBarrier::Math {
                                    start: base + ev_start,
                                    text: String::new(),
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                    }
                    "m:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_mt = true;
                    }
                    "w:fldSimple"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        fld_simple_depth += 1;
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none()
                            && del_depth == 0
                            && math_depth == 0
                            && !sdt_blocks_edit(&sdt_stack)
                        {
                            if cf_sep_stack.is_empty() {
                                outer = Some(OuterBarrier::FldSimple {
                                    start: base + ev_start,
                                    text: String::new(),
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                    }
                    "w:sdt"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        sdt_depth += 1;
                        let suppressed_by_run = if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                            true
                        } else {
                            outer.is_some()
                        };
                        let in_cf = !suppressed_by_run && !cf_sep_stack.is_empty();
                        if in_cf && !sdt_blocks_edit(&sdt_stack) {
                            cf_start.get_or_insert(base + ev_start);
                        }
                        sdt_stack.push(SdtFrame {
                            abs_start: base + ev_start,
                            is_citation: false,
                            in_cf,
                            suppressed_by_run,
                            tail_start: None,
                            saw_content_after_cf: false,
                            saved_barriers_len: barriers.len(),
                            content_started: false,
                            content_end_start: None,
                            display_text: String::new(),
                        });
                    }
                    "w:sdtPr" | "w:sdtEndPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        sdt_pr_depth += 1;
                    }
                    "w:sdtContent"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        let allow_edit = include_sdt && !sdt_blocks_edit(&sdt_stack);
                        if let Some(frame) = sdt_stack.last_mut()
                            && allow_edit
                            && !frame.in_cf
                            && !frame.suppressed_by_run
                            && !frame.content_started
                            && frame.tail_start.is_none()
                            && outer.is_none()
                            && cf_sep_stack.is_empty()
                        {
                            frame.content_started = true;
                            barriers.push(ProtectedBarrier {
                                span: ByteSpan {
                                    start: frame.abs_start,
                                    end: base + ev_end,
                                },
                                kind: BarrierKind::Other,
                                visible_text: String::new(),
                            });
                        }
                    }
                    "w:tag" if sdt_pr_depth > 0 && embedded_depth == 0 => {
                        if elem_has_citation_tag(e)
                            && let Some(last) = sdt_stack.last_mut()
                        {
                            last.is_citation = true;
                        }
                    }
                    "w:drawing" | "w:pict" | "w:object"
                        if p_depth == 1 && ppr_depth == 0 && sdt_pr_depth == 0 && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        embedded_depth += 1;
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                            if cf_sep_stack.is_empty() {
                                outer = Some(OuterBarrier::Embedded {
                                    start: base + ev_start,
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                    }
                    "w:hyperlink" | "w:moveTo" | "w:smartTag" | "w:customXml"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                            if cf_sep_stack.is_empty() {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start: base + ev_start,
                                        end: base + ev_end,
                                    },
                                    kind: BarrierKind::Other,
                                    visible_text: String::new(),
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                    }
                    "mc:AlternateContent" | "mc:Choice"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        }
                    }
                    "w:commentRangeStart"
                    | "w:commentRangeEnd"
                    | "w:bookmarkStart"
                    | "w:bookmarkEnd"
                    | "w:moveFromRangeStart"
                    | "w:moveFromRangeEnd"
                    | "w:moveToRangeStart"
                    | "w:moveToRangeEnd"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                            if cf_sep_stack.is_empty() {
                                outer = Some(OuterBarrier::Marker {
                                    start: base + ev_start,
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                    }
                    "w:r"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                            r.nested_run_depth += 1;
                        } else if outer.is_none()
                            && del_depth == 0
                            && math_depth == 0
                            && fld_simple_depth == 0
                            && !sdt_blocks_edit(&sdt_stack)
                        {
                            active_run = Some(ActiveRun {
                                abs_start: base + ev_start,
                                rpr_depth: 0,
                                nested_run_depth: 0,
                                has_wt: false,
                                wt_count: 0,
                                has_barrier: false,
                                pending_open_barrier: None,
                            });
                        }
                    }
                    "w:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_wt = true;
                        if let Some(r) = active_run.as_mut() {
                            r.has_wt = true;
                            r.wt_count += 1;
                        }
                    }
                    "w:instrText"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_instr = true;
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        }
                    }
                    "w:fldChar"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && outer.is_none()
                            && del_depth == 0
                            && math_depth == 0
                            && fld_simple_depth == 0
                            && !in_rpr =>
                    {
                        handle_barrier_fld_char(
                            e,
                            ev_start,
                            ev_end,
                            &mut active_run,
                            &mut sdt_stack,
                            &mut cf_sep_stack,
                            &mut cf_start,
                            &mut cf_last_end,
                            &mut cf_display,
                            &mut barriers,
                        );
                    }
                    "w:tab"
                    | "w:br"
                    | "w:cr"
                    | "w:ptab"
                    | "w:noBreakHyphen"
                    | "w:softHyphen"
                    | "w:sym"
                    | "w:commentReference"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:footnoteRef"
                    | "w:endnoteRef"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                            if cf_sep_stack.is_empty() {
                                outer = Some(OuterBarrier::Marker {
                                    start: base + ev_start,
                                });
                            } else {
                                cf_start.get_or_insert(base + ev_start);
                            }
                        }
                        if qname == "w:noBreakHyphen" {
                            push_display_char(
                                '\u{2011}',
                                &mut outer,
                                &cf_sep_stack,
                                &mut cf_display,
                                &mut sdt_stack,
                                del_depth,
                                in_instr,
                            );
                        } else if qname == "w:sym"
                            && let Some(ch) = crate::index::decode_w_sym_elem(e)
                        {
                            push_display_char(
                                ch,
                                &mut outer,
                                &cf_sep_stack,
                                &mut cf_display,
                                &mut sdt_stack,
                                del_depth,
                                in_instr,
                            );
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
                if p_depth == 1 && ppr_depth == 0 {
                    match qname {
                        "w:drawing" | "w:pict" | "w:object" if sdt_pr_depth == 0 && !in_rpr => {
                            mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else if embedded_depth == 0
                                && outer.is_none()
                                && !sdt_blocks_edit(&sdt_stack)
                            {
                                if cf_sep_stack.is_empty() {
                                    barriers.push(ProtectedBarrier {
                                        span: ByteSpan {
                                            start: base + ev_start,
                                            end: base + ev_end,
                                        },
                                        kind: BarrierKind::Other,
                                        visible_text: String::new(),
                                    });
                                } else {
                                    cf_start.get_or_insert(base + ev_start);
                                    cf_last_end = Some(base + ev_end);
                                }
                            }
                        }
                        "w:tag" if sdt_pr_depth > 0 && embedded_depth == 0 => {
                            if elem_has_citation_tag(e)
                                && let Some(last) = sdt_stack.last_mut()
                            {
                                last.is_citation = true;
                            }
                        }
                        "w:proofErr" | "w:noProof" => {}
                        "w:t" if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr => {
                            if let Some(r) = active_run.as_mut() {
                                r.has_wt = true;
                                r.wt_count += 1;
                            }
                        }
                        "w:fldChar"
                            if sdt_pr_depth == 0
                                && embedded_depth == 0
                                && outer.is_none()
                                && del_depth == 0
                                && math_depth == 0
                                && fld_simple_depth == 0
                                && !in_rpr =>
                        {
                            handle_barrier_fld_char(
                                e,
                                ev_start,
                                ev_end,
                                &mut active_run,
                                &mut sdt_stack,
                                &mut cf_sep_stack,
                                &mut cf_start,
                                &mut cf_last_end,
                                &mut cf_display,
                                &mut barriers,
                            );
                        }
                        "w:tab"
                        | "w:br"
                        | "w:cr"
                        | "w:ptab"
                        | "w:noBreakHyphen"
                        | "w:softHyphen"
                        | "w:sym"
                        | "w:commentReference"
                        | "w:commentRangeStart"
                        | "w:commentRangeEnd"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:footnoteRef"
                        | "w:endnoteRef"
                        | "w:bookmarkStart"
                        | "w:bookmarkEnd"
                        | "w:moveFromRangeStart"
                        | "w:moveFromRangeEnd"
                        | "w:moveToRangeStart"
                        | "w:moveToRangeEnd"
                            if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr =>
                        {
                            mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                                if cf_sep_stack.is_empty() {
                                    barriers.push(ProtectedBarrier {
                                        span: ByteSpan {
                                            start: base + ev_start,
                                            end: base + ev_end,
                                        },
                                        kind: BarrierKind::Other,
                                        visible_text: String::new(),
                                    });
                                } else {
                                    cf_start.get_or_insert(base + ev_start);
                                    cf_last_end = Some(base + ev_end);
                                }
                            }
                            if qname == "w:noBreakHyphen" {
                                push_display_char(
                                    '\u{2011}',
                                    &mut outer,
                                    &cf_sep_stack,
                                    &mut cf_display,
                                    &mut sdt_stack,
                                    del_depth,
                                    in_instr,
                                );
                            } else if qname == "w:sym"
                                && let Some(ch) = crate::index::decode_w_sym_elem(e)
                            {
                                push_display_char(
                                    ch,
                                    &mut outer,
                                    &cf_sep_stack,
                                    &mut cf_display,
                                    &mut sdt_stack,
                                    del_depth,
                                    in_instr,
                                );
                            }
                        }
                        "mc:AlternateContent" | "mc:Choice"
                            if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr =>
                        {
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            }
                        }
                        "m:oMath" | "m:oMathPara"
                            if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr =>
                        {
                            mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else if outer.is_none()
                                && del_depth == 0
                                && math_depth == 0
                                && !sdt_blocks_edit(&sdt_stack)
                            {
                                if cf_sep_stack.is_empty() {
                                    barriers.push(ProtectedBarrier {
                                        span: ByteSpan {
                                            start: base + ev_start,
                                            end: base + ev_end,
                                        },
                                        kind: BarrierKind::Math,
                                        visible_text: String::new(),
                                    });
                                } else {
                                    cf_start.get_or_insert(base + ev_start);
                                    cf_last_end = Some(base + ev_end);
                                }
                            }
                        }
                        "w:fldSimple" if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr => {
                            mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else if outer.is_none()
                                && del_depth == 0
                                && math_depth == 0
                                && fld_simple_depth == 0
                                && !sdt_blocks_edit(&sdt_stack)
                            {
                                if cf_sep_stack.is_empty() {
                                    barriers.push(ProtectedBarrier {
                                        span: ByteSpan {
                                            start: base + ev_start,
                                            end: base + ev_end,
                                        },
                                        kind: BarrierKind::Field,
                                        visible_text: String::new(),
                                    });
                                } else {
                                    cf_start.get_or_insert(base + ev_start);
                                    cf_last_end = Some(base + ev_end);
                                }
                            }
                        }
                        "w:del" | "w:moveFrom" | "w:hyperlink" | "w:moveTo" | "w:sdt"
                        | "w:smartTag" | "w:customXml"
                            if sdt_pr_depth == 0 && embedded_depth == 0 && !in_rpr =>
                        {
                            mark_sdt_tail_content(&mut sdt_stack, &cf_sep_stack);
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else if outer.is_none() && !sdt_blocks_edit(&sdt_stack) {
                                if cf_sep_stack.is_empty() {
                                    barriers.push(ProtectedBarrier {
                                        span: ByteSpan {
                                            start: base + ev_start,
                                            end: base + ev_end,
                                        },
                                        kind: BarrierKind::Other,
                                        visible_text: String::new(),
                                    });
                                } else {
                                    cf_start.get_or_insert(base + ev_start);
                                    cf_last_end = Some(base + ev_end);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)
                if fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && sdt_pr_depth == 0
                    && embedded_depth == 0 =>
            {
                if let Some(decoded) = decode_inline_text_event(&ev, base + ev_start)? {
                    let txt = decoded.as_ref();
                    if in_mt {
                        if let Some(OuterBarrier::Math { text, .. }) = outer.as_mut() {
                            text.push_str(txt);
                        }
                    } else if in_wt && del_depth == 0 && !in_instr {
                        if let Some(OuterBarrier::FldSimple { text, .. }) = outer.as_mut() {
                            text.push_str(txt);
                        } else if let Some(frame) = sdt_stack.iter_mut().find(|s| {
                            !s.in_cf && !s.suppressed_by_run && (!include_sdt || s.is_citation)
                        }) {
                            frame.display_text.push_str(txt);
                        } else if cf_sep_stack.first() == Some(&true) {
                            cf_display.push_str(txt);
                        }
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
                    "w:p" => {
                        if p_depth == 1
                            && !cf_sep_stack.is_empty()
                            && let (Some(start), Some(end)) = (cf_start.take(), cf_last_end.take())
                        {
                            barriers.push(ProtectedBarrier {
                                span: ByteSpan { start, end },
                                kind: BarrierKind::Field,
                                visible_text: std::mem::take(&mut cf_display),
                            });
                        }
                        p_depth = p_depth.saturating_sub(1);
                    }
                    "w:pPr" if p_depth == 1 && embedded_depth == 0 => {
                        ppr_depth = ppr_depth.saturating_sub(1);
                    }
                    "w:rPr" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.rpr_depth = r.rpr_depth.saturating_sub(1);
                        }
                    }
                    "w:del" | "w:moveFrom"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        del_depth = del_depth.saturating_sub(1);
                        if del_depth == 0 {
                            if let Some(OuterBarrier::Del { start }) = outer {
                                outer = None;
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start,
                                        end: base + ev_end,
                                    },
                                    kind: BarrierKind::Other,
                                    visible_text: String::new(),
                                });
                            } else if !cf_sep_stack.is_empty()
                                && outer.is_none()
                                && active_run.is_none()
                                && !sdt_blocks_edit(&sdt_stack)
                            {
                                cf_last_end = Some(base + ev_end);
                            }
                        }
                    }
                    "m:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_mt = false;
                    }
                    "m:oMath" | "m:oMathPara"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        math_depth = math_depth.saturating_sub(1);
                        if math_depth == 0 && matches!(outer, Some(OuterBarrier::Math { .. })) {
                            if let Some(OuterBarrier::Math { start, text }) = outer.take() {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start,
                                        end: base + ev_end,
                                    },
                                    kind: BarrierKind::Math,
                                    visible_text: text,
                                });
                            }
                        } else if math_depth == 0
                            && !cf_sep_stack.is_empty()
                            && outer.is_none()
                            && active_run.is_none()
                            && del_depth == 0
                            && !sdt_blocks_edit(&sdt_stack)
                        {
                            cf_last_end = Some(base + ev_end);
                        }
                    }
                    "w:fldSimple"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        fld_simple_depth = fld_simple_depth.saturating_sub(1);
                        if fld_simple_depth == 0
                            && matches!(outer, Some(OuterBarrier::FldSimple { .. }))
                        {
                            if let Some(OuterBarrier::FldSimple { start, text }) = outer.take() {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start,
                                        end: base + ev_end,
                                    },
                                    kind: BarrierKind::Field,
                                    visible_text: text,
                                });
                            }
                        } else if fld_simple_depth == 0
                            && !cf_sep_stack.is_empty()
                            && outer.is_none()
                            && active_run.is_none()
                            && del_depth == 0
                            && math_depth == 0
                            && !sdt_blocks_edit(&sdt_stack)
                        {
                            cf_last_end = Some(base + ev_end);
                        }
                    }
                    "w:sdtPr" | "w:sdtEndPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        sdt_pr_depth = sdt_pr_depth.saturating_sub(1);
                    }
                    "w:sdtContent"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        let allow_edit = include_sdt && !sdt_blocks_edit(&sdt_stack);
                        if let Some(frame) = sdt_stack.last_mut()
                            && allow_edit
                            && !frame.in_cf
                            && !frame.suppressed_by_run
                            && (frame.content_started || frame.tail_start.is_some())
                            && outer.is_none()
                            && cf_sep_stack.is_empty()
                            && frame.content_end_start.is_none()
                        {
                            frame.content_end_start = Some(base + ev_start);
                        }
                    }
                    "w:sdt"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        sdt_depth = sdt_depth.saturating_sub(1);
                        if let Some(frame) = sdt_stack.pop() {
                            if outer.is_some() || frame.suppressed_by_run {
                                // Covered by enclosing outer barrier or active_run barrier.
                            } else if !frame.in_cf && cf_sep_stack.is_empty() {
                                if !sdt_blocks_edit(&sdt_stack) {
                                    if !include_sdt || frame.is_citation {
                                        if let Some(tail_start) = frame.tail_start {
                                            if frame.saw_content_after_cf {
                                                barriers.truncate(frame.saved_barriers_len);
                                                barriers.push(ProtectedBarrier {
                                                    span: ByteSpan {
                                                        start: tail_start,
                                                        end: base + ev_end,
                                                    },
                                                    kind: BarrierKind::Other,
                                                    visible_text: String::new(),
                                                });
                                            }
                                        } else {
                                            barriers.truncate(frame.saved_barriers_len);
                                            barriers.push(ProtectedBarrier {
                                                span: ByteSpan {
                                                    start: frame.abs_start,
                                                    end: base + ev_end,
                                                },
                                                kind: if frame.is_citation {
                                                    BarrierKind::Field
                                                } else {
                                                    BarrierKind::Other
                                                },
                                                visible_text: if frame.is_citation {
                                                    frame.display_text
                                                } else {
                                                    String::new()
                                                },
                                            });
                                        }
                                    } else if frame.tail_start.is_some() {
                                        if frame.saw_content_after_cf {
                                            let close_start =
                                                frame.content_end_start.unwrap_or(base + ev_start);
                                            barriers.push(ProtectedBarrier {
                                                span: ByteSpan {
                                                    start: close_start,
                                                    end: base + ev_end,
                                                },
                                                kind: BarrierKind::Other,
                                                visible_text: String::new(),
                                            });
                                        }
                                    } else {
                                        let close_start = if frame.content_started {
                                            frame.content_end_start.unwrap_or(base + ev_start)
                                        } else {
                                            barriers.truncate(frame.saved_barriers_len);
                                            frame.abs_start
                                        };
                                        barriers.push(ProtectedBarrier {
                                            span: ByteSpan {
                                                start: close_start,
                                                end: base + ev_end,
                                            },
                                            kind: BarrierKind::Other,
                                            visible_text: String::new(),
                                        });
                                    }
                                }
                            } else if !cf_sep_stack.is_empty() && !sdt_blocks_edit(&sdt_stack) {
                                if !frame.in_cf && (!include_sdt || frame.is_citation) {
                                    if let Some(tail_start) = frame.tail_start {
                                        barriers.truncate(frame.saved_barriers_len);
                                        barriers.push(ProtectedBarrier {
                                            span: ByteSpan {
                                                start: tail_start,
                                                end: base + ev_end,
                                            },
                                            kind: BarrierKind::Other,
                                            visible_text: String::new(),
                                        });
                                    } else {
                                        barriers.truncate(frame.saved_barriers_len);
                                        barriers.push(ProtectedBarrier {
                                            span: ByteSpan {
                                                start: frame.abs_start,
                                                end: base + ev_end,
                                            },
                                            kind: if frame.is_citation {
                                                BarrierKind::Field
                                            } else {
                                                BarrierKind::Other
                                            },
                                            visible_text: if frame.is_citation {
                                                frame.display_text
                                            } else {
                                                String::new()
                                            },
                                        });
                                    }
                                    cf_start = Some(base + ev_end);
                                    cf_last_end = Some(base + ev_end);
                                    cf_display.clear();
                                } else if sdt_depth == 0 {
                                    cf_last_end = Some(base + ev_end);
                                }
                            }
                        }
                    }
                    "w:drawing" | "w:pict" | "w:object"
                        if p_depth == 1 && ppr_depth == 0 && sdt_pr_depth == 0 && !in_rpr =>
                    {
                        embedded_depth = embedded_depth.saturating_sub(1);
                        if embedded_depth == 0 {
                            if let Some(OuterBarrier::Embedded { start }) = outer {
                                outer = None;
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start,
                                        end: base + ev_end,
                                    },
                                    kind: BarrierKind::Other,
                                    visible_text: String::new(),
                                });
                            } else if !cf_sep_stack.is_empty()
                                && outer.is_none()
                                && active_run.is_none()
                                && !sdt_blocks_edit(&sdt_stack)
                            {
                                cf_last_end = Some(base + ev_end);
                            }
                        }
                    }
                    "w:hyperlink" | "w:moveTo" | "w:smartTag" | "w:customXml"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if outer.is_none() && active_run.is_none() && !sdt_blocks_edit(&sdt_stack) {
                            if cf_sep_stack.is_empty() {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start: base + ev_start,
                                        end: base + ev_end,
                                    },
                                    kind: BarrierKind::Other,
                                    visible_text: String::new(),
                                });
                            } else {
                                cf_last_end = Some(base + ev_end);
                            }
                        }
                    }
                    "w:commentRangeStart"
                    | "w:commentRangeEnd"
                    | "w:bookmarkStart"
                    | "w:bookmarkEnd"
                    | "w:moveFromRangeStart"
                    | "w:moveFromRangeEnd"
                    | "w:moveToRangeStart"
                    | "w:moveToRangeEnd"
                    | "w:tab"
                    | "w:br"
                    | "w:cr"
                    | "w:ptab"
                    | "w:noBreakHyphen"
                    | "w:softHyphen"
                    | "w:sym"
                    | "w:commentReference"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:footnoteRef"
                    | "w:endnoteRef"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        if let Some(OuterBarrier::Marker { start }) = outer.take() {
                            barriers.push(ProtectedBarrier {
                                span: ByteSpan {
                                    start,
                                    end: base + ev_end,
                                },
                                kind: BarrierKind::Other,
                                visible_text: String::new(),
                            });
                        } else if !cf_sep_stack.is_empty()
                            && outer.is_none()
                            && active_run.is_none()
                            && !sdt_blocks_edit(&sdt_stack)
                        {
                            cf_last_end = Some(base + ev_end);
                        }
                    }
                    "w:t"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_wt = false;
                    }
                    "w:instrText"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0
                            && !in_rpr =>
                    {
                        in_instr = false;
                    }
                    "w:r"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_pr_depth == 0
                            && embedded_depth == 0 =>
                    {
                        if let Some(r) = active_run.as_mut()
                            && r.nested_run_depth > 0
                        {
                            r.nested_run_depth -= 1;
                        } else if let Some(mut r) = active_run.take() {
                            let run_end = base + ev_end;
                            if let Some((start, vis)) = r.pending_open_barrier.take() {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start,
                                        end: run_end,
                                    },
                                    kind: BarrierKind::Field,
                                    visible_text: vis,
                                });
                                if cf_sep_stack.is_empty() {
                                    close_cf_for_sdt_stack(&mut sdt_stack, run_end, barriers.len());
                                }
                            } else if !cf_sep_stack.is_empty() {
                                cf_start.get_or_insert(r.abs_start);
                                cf_last_end = Some(run_end);
                            } else if r.has_barrier || !r.has_wt || r.wt_count != 1 {
                                barriers.push(ProtectedBarrier {
                                    span: ByteSpan {
                                        start: r.abs_start,
                                        end: run_end,
                                    },
                                    kind: BarrierKind::Other,
                                    visible_text: String::new(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(barriers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocumentIndex, PatchSet};

    #[test]
    fn prooferr_and_noproof_do_not_split_editable_cluster_and_skip_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Adaptive </w:t></w:r>"#,
            r#"<w:proofErr w:type="spellStart"/>"#,
            r#"<w:r><w:rPr><w:noProof/><w:b/></w:rPr><w:t>circu</w:t></w:r>"#,
            r#"<w:proofErr w:type="spellEnd"/>"#,
            r#"<w:r><w:t>lation</w:t></w:r>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t> weakens</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t> FALLBACK</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let clusters = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].combined_text, "Adaptive circulation");
        assert_eq!(clusters[0].runs.len(), 3);
        assert_eq!(clusters[1].combined_text, " weakens");
        assert_eq!(clusters[1].runs.len(), 1);

        // Replacing from run 1 to run 2 absorbs the intervening <w:proofErr w:type="spellEnd"/> cleanly.
        let mut patches = PatchSet::new();
        patches.replace(
            ByteSpan {
                start: clusters[0].runs[1].run_span.start,
                end: clusters[0].runs[2].run_span.end,
            },
            r#"<w:r><w:t>cell</w:t></w:r>"#,
        );
        let updated = patches.apply(doc).unwrap();
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "Adaptive cell weakens");
    }

    #[test]
    fn include_sdt_extracts_non_citation_sdt_runs_as_isolated_clusters() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Author: </w:t></w:r>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="AuthorName"/></w:sdtPr><w:sdtContent><w:r><w:t>Jane Doe</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v2"/></w:sdtPr><w:sdtContent><w:r><w:t>(Smith, 2020)</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let default_clusters = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(default_clusters.len(), 1);
        assert_eq!(default_clusters[0].combined_text, "Author: ");

        let sdt_clusters =
            extract_editable_clusters_with_opts(doc, idx.paragraphs[0].span, true).unwrap();
        assert_eq!(sdt_clusters.len(), 2);
        assert_eq!(sdt_clusters[0].combined_text, "Author: ");
        assert_eq!(sdt_clusters[1].combined_text, "Jane Doe");
    }

    #[test]
    fn comment_range_markers_create_cluster_barriers_across_start_empty_and_del() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Alpha </w:t></w:r><w:commentRangeStart w:id="1"/><w:r><w:t>Beta</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:t xml:space="preserve"> Gamma</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Left</w:t></w:r><w:commentRangeStart w:id="2"></w:commentRangeStart><w:r><w:t>Mid</w:t></w:r><w:commentRangeEnd w:id="2"></w:commentRangeEnd><w:r><w:t>Right</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Before</w:t></w:r><w:commentRangeStart w:id="3"/><w:commentRangeEnd w:id="3"/><w:del w:id="4" w:author="A"><w:r><w:delText>old</w:delText></w:r></w:del><w:r><w:t>After</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        for include_sdt in [false, true] {
            let c0 = extract_editable_clusters_with_opts(doc, idx.paragraphs[0].span, include_sdt)
                .unwrap();
            let t0: Vec<&str> = c0.iter().map(|c| c.combined_text.as_str()).collect();
            assert_eq!(t0, vec!["Alpha ", "Beta", " Gamma"]);

            let c1 = extract_editable_clusters_with_opts(doc, idx.paragraphs[1].span, include_sdt)
                .unwrap();
            let t1: Vec<&str> = c1.iter().map(|c| c.combined_text.as_str()).collect();
            assert_eq!(t1, vec!["Left", "Mid", "Right"]);

            let c2 = extract_editable_clusters_with_opts(doc, idx.paragraphs[2].span, include_sdt)
                .unwrap();
            let t2: Vec<&str> = c2.iter().map(|c| c.combined_text.as_str()).collect();
            assert_eq!(t2, vec!["Before", "After"]);
        }

        let default_c0 = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(default_c0.len(), 3);
    }

    #[test]
    fn guards_inline_symbol_hyphens_hyperlinks_and_move_from_in_clusters() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Alpha </w:t></w:r><w:r><w:t>x</w:t><w:noBreakHyphen/><w:t>y</w:t></w:r><w:r><w:sym w:font="Symbol" w:char="F061"/></w:r><w:r><w:t>a</w:t><w:softHyphen/><w:t>b</w:t></w:r><w:r><w:t xml:space="preserve"> Beta</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r><w:hyperlink><w:r><w:t>portal</w:t></w:r></w:hyperlink><w:r><w:t xml:space="preserve"> details</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Before</w:t></w:r><w:moveFrom w:id="9" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>MovedOld</w:t></w:r></w:moveFrom><w:r><w:t>After</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let c0 = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        let t0: Vec<&str> = c0.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t0, vec!["Alpha ", " Beta"]);

        let c1 = extract_editable_clusters(doc, idx.paragraphs[1].span).unwrap();
        let t1: Vec<&str> = c1.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t1, vec!["See ", "portal", " details"]);

        let c2 = extract_editable_clusters(doc, idx.paragraphs[2].span).unwrap();
        let t2: Vec<&str> = c2.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t2, vec!["Before", "After"]);
    }

    #[test]
    fn embedded_drawing_pict_and_object_act_as_barriers_and_isolate_textbox_runs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office"><w:body>"#,
            // p0: <w:drawing> with nested <w:txbxContent>
            r#"<w:p><w:r><w:t>Before</w:t></w:r><w:r><w:drawing><wp:inline><w:txbxContent><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>BoxText</w:t></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r><w:r><w:t>After</w:t></w:r></w:p>"#,
            // p1: <w:pict> with nested <w:txbxContent>
            r#"<w:p><w:r><w:t>Left</w:t></w:r><w:r><w:pict><v:shape><v:textbox><w:txbxContent><w:p><w:r><w:t>VmlText</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></w:r><w:r><w:t>Right</w:t></w:r></w:p>"#,
            // p2: mixed run containing both <w:t> and <w:drawing> (plus inner textbox) must become a barrier
            r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r><w:r><w:t>Fig 1</w:t><w:drawing><wp:inline><w:txbxContent><w:p><w:r><w:t>CaptionInside</w:t></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r><w:r><w:t xml:space="preserve"> below</w:t></w:r></w:p>"#,
            // p3: <w:object> (both Start/End and Empty, plus mixed run)
            r#"<w:p><w:r><w:t>Alpha</w:t></w:r><w:r><w:object><o:OLEObject Type="Embed"/></w:object></w:r><w:r><w:t>Obj</w:t><w:object/></w:r><w:r><w:t>Omega</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let body_paras: Vec<_> = idx.paragraphs.iter().filter(|p| !p.in_textbox).collect();
        assert_eq!(body_paras.len(), 4);

        let c0 = extract_editable_clusters(doc, body_paras[0].span).unwrap();
        let t0: Vec<&str> = c0.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t0, vec!["Before", "After"]);

        let c1 = extract_editable_clusters(doc, body_paras[1].span).unwrap();
        let t1: Vec<&str> = c1.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t1, vec!["Left", "Right"]);

        let c2 = extract_editable_clusters(doc, body_paras[2].span).unwrap();
        let t2: Vec<&str> = c2.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t2, vec!["See ", " below"]);

        let c3 = extract_editable_clusters(doc, body_paras[3].span).unwrap();
        let t3: Vec<&str> = c3.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(t3, vec!["Alpha", "Omega"]);

        let txbx_paras: Vec<_> = idx.paragraphs.iter().filter(|p| p.in_textbox).collect();
        assert_eq!(txbx_paras.len(), 3);
        let tb0 = extract_editable_clusters(doc, txbx_paras[0].span).unwrap();
        assert_eq!(
            tb0.iter()
                .map(|c| c.combined_text.as_str())
                .collect::<Vec<_>>(),
            vec!["BoxText"]
        );
        let tb1 = extract_editable_clusters(doc, txbx_paras[1].span).unwrap();
        assert_eq!(
            tb1.iter()
                .map(|c| c.combined_text.as_str())
                .collect::<Vec<_>>(),
            vec!["VmlText"]
        );
    }

    #[test]
    fn extract_protected_barriers_covers_math_fields_sdt_and_never_overlaps_clusters() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Value </w:t></w:r>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="w14"><m:oMath><m:r><m:t>x</m:t></m:r><m:r><m:t>+1</m:t></m:r></m:oMath></mc:Choice><mc:Fallback><m:oMath><m:r><m:t>BAD</m:t></m:r></m:oMath></mc:Fallback></mc:AlternateContent>"#,
            r#"<w:r><w:t xml:space="preserve"> per </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"a":1} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Smith, 2020)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> and </w:t></w:r>"#,
            r#"<w:fldSimple w:instr=" REF _Ref1 "><w:r><w:t>Fig. 1</w:t></w:r></w:fldSimple>"#,
            r#"<w:r><w:tab/></w:r>"#,
            r#"<w:del w:id="1" w:author="A"><w:r><w:delText>gone</w:delText></w:r></w:del>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="AuthorName"/></w:sdtPr><w:sdtContent><w:r><w:t>Jane</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="ZOTERO_CITATION"/></w:sdtPr><w:sdtContent><w:r><w:t>(Doe, 2021)</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"<w:hyperlink><w:r><w:t>link</w:t></w:r></w:hyperlink>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let p_span = idx.paragraphs[0].span;

        for include_sdt in [false, true] {
            let clusters = extract_editable_clusters_with_opts(doc, p_span, include_sdt).unwrap();
            let barriers = extract_protected_barriers_with_opts(doc, p_span, include_sdt).unwrap();

            // Strictly ordered and non-overlapping among barriers.
            for pair in barriers.windows(2) {
                assert!(
                    pair[0].span.end <= pair[1].span.start,
                    "barriers overlap: {pair:?}"
                );
            }
            // Never overlaps any editable run.
            for c in &clusters {
                for r in &c.runs {
                    for b in &barriers {
                        assert!(
                            r.run_span.end <= b.span.start || b.span.end <= r.run_span.start,
                            "run {:?} overlaps barrier {:?}",
                            r.run_span,
                            b.span
                        );
                    }
                }
            }

            assert_eq!(barriers[0].kind, BarrierKind::Math);
            assert_eq!(barriers[0].visible_text, "x+1");
            assert!(barriers[0].span.slice(doc).starts_with("<m:oMath>"));
            assert!(barriers[0].span.slice(doc).ends_with("</m:oMath>"));

            assert_eq!(barriers[1].kind, BarrierKind::Field);
            assert_eq!(barriers[1].visible_text, "(Smith, 2020)");
            assert!(barriers[1].span.slice(doc).contains("ADDIN ZOTERO_ITEM"));

            assert_eq!(barriers[2].kind, BarrierKind::Field);
            assert_eq!(barriers[2].visible_text, "Fig. 1");

            assert_eq!(barriers[3].kind, BarrierKind::Other); // <w:tab/>
            assert_eq!(barriers[3].visible_text, "");

            assert_eq!(barriers[4].kind, BarrierKind::Other); // <w:del>
            assert_eq!(barriers[4].visible_text, "");

            if !include_sdt {
                assert_eq!(barriers[5].kind, BarrierKind::Other); // non-citation sdt
                assert_eq!(barriers[5].visible_text, "");
                assert_eq!(barriers[6].kind, BarrierKind::Field); // citation sdt
                assert_eq!(barriers[6].visible_text, "(Doe, 2021)");
                assert_eq!(barriers[7].kind, BarrierKind::Other); // <w:hyperlink>
                assert_eq!(barriers[8].kind, BarrierKind::Other); // </w:hyperlink>
                assert_eq!(barriers.len(), 9);
            } else {
                // Non-citation SDT splits into open and close Other markers around "Jane".
                assert_eq!(barriers[5].kind, BarrierKind::Other);
                assert_eq!(barriers[6].kind, BarrierKind::Other);
                assert_eq!(barriers[7].kind, BarrierKind::Field); // citation sdt
                assert_eq!(barriers[7].visible_text, "(Doe, 2021)");
                assert_eq!(barriers[8].kind, BarrierKind::Other); // <w:hyperlink>
                assert_eq!(barriers[9].kind, BarrierKind::Other); // </w:hyperlink>
                assert_eq!(barriers.len(), 10);
            }
        }
    }

    #[test]
    fn math_inside_ins_vs_del_and_adjacent_del_barriers() {
        let doc = concat!(
            r#"<w:document xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0: <w:ins> wrapping <m:oMath> alongside runs inside and outside <w:ins>
            r#"<w:p><w:ins w:id="1" w:author="A"><w:r><w:t xml:space="preserve">Before </w:t></w:r><m:oMath><m:r><m:t>y</m:t></m:r><w:ins w:id="9" w:author="A"/></m:oMath><w:r><w:t xml:space="preserve"> after</w:t></w:r></w:ins></w:p>"#,
            // p1: <w:del> wrapping <m:oMath> must remain BarrierKind::Other, while sibling <w:ins><m:oMath> is Math
            r#"<w:p><w:r><w:t xml:space="preserve">Left </w:t></w:r><w:del w:id="2" w:author="A"><m:oMath><m:r><m:t>old</m:t></m:r></m:oMath></w:del><w:ins w:id="3" w:author="A"><m:oMath><m:r><m:t>new</m:t></m:r></m:oMath></w:ins><w:r><w:t xml:space="preserve"> right</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let c0 = extract_editable_clusters_with_opts(doc, idx.paragraphs[0].span, false).unwrap();
        assert_eq!(c0.len(), 2);
        assert_eq!(c0[0].combined_text, "Before ");
        assert!(c0[0].ins_wrapper.is_some());
        assert_eq!(c0[1].combined_text, " after");
        assert!(c0[1].ins_wrapper.is_some());
        assert_eq!(c0[0].ins_wrapper, c0[1].ins_wrapper);

        let b0 = extract_protected_barriers_with_opts(doc, idx.paragraphs[0].span, false).unwrap();
        assert_eq!(b0.len(), 1);
        assert_eq!(b0[0].kind, BarrierKind::Math);
        assert_eq!(b0[0].visible_text, "y");

        let b1 = extract_protected_barriers_with_opts(doc, idx.paragraphs[1].span, false).unwrap();
        assert_eq!(b1.len(), 2);
        assert_eq!(b1[0].kind, BarrierKind::Other);
        assert_eq!(b1[1].kind, BarrierKind::Math);
        assert_eq!(b1[1].visible_text, "new");
    }

    #[test]
    fn nested_rpr_inside_rpr_change_does_not_corrupt_editable_run_rpr_xml() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:rPr><w:b/><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t xml:space="preserve">Alpha </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:u w:val="single"/><w:rPrChange w:id="2" w:author="Ed"><w:rPr/></w:rPrChange></w:rPr><w:t>Beta</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let clusters = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].runs.len(), 2);
        assert_eq!(
            clusters[0].runs[0].rpr_xml.as_deref(),
            Some(
                r#"<w:rPr><w:b/><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr>"#
            )
        );
        assert_eq!(
            clusters[0].runs[1].rpr_xml.as_deref(),
            Some(
                r#"<w:rPr><w:u w:val="single"/><w:rPrChange w:id="2" w:author="Ed"><w:rPr/></w:rPrChange></w:rPr>"#
            )
        );
    }

    #[test]
    fn multi_paragraph_complex_field_isolates_runs_and_emits_paragraph_barriers() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Before </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _Ref1 </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Part1</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Part2</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Part3</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> After</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 3);

        let c0 = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(
            c0.iter()
                .map(|c| c.combined_text.as_str())
                .collect::<Vec<_>>(),
            vec!["Before "]
        );
        let b0 = extract_protected_barriers_with_opts(doc, idx.paragraphs[0].span, false).unwrap();
        assert_eq!(b0.len(), 1);
        assert_eq!(b0[0].kind, BarrierKind::Field);
        assert_eq!(b0[0].visible_text, "Part1");
        assert!(b0[0].span.start >= c0[0].runs[0].run_span.end);
        assert!(b0[0].span.end < idx.paragraphs[0].span.end);

        let c1 = extract_editable_clusters(doc, idx.paragraphs[1].span).unwrap();
        assert!(
            c1.is_empty(),
            "middle paragraph inside field must not leak editable runs"
        );
        let b1 = extract_protected_barriers_with_opts(doc, idx.paragraphs[1].span, false).unwrap();
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0].kind, BarrierKind::Field);
        assert_eq!(b1[0].visible_text, "Part2");
        assert!(b1[0].span.slice(doc).starts_with("<w:r>"));
        assert!(b1[0].span.end < idx.paragraphs[1].span.end);

        let c2 = extract_editable_clusters(doc, idx.paragraphs[2].span).unwrap();
        assert_eq!(
            c2.iter()
                .map(|c| c.combined_text.as_str())
                .collect::<Vec<_>>(),
            vec![" After"]
        );
        let b2 = extract_protected_barriers_with_opts(doc, idx.paragraphs[2].span, false).unwrap();
        assert_eq!(b2.len(), 1);
        assert_eq!(b2[0].kind, BarrierKind::Field);
        assert_eq!(b2[0].visible_text, "Part3");
        assert!(
            b2[0]
                .span
                .slice(doc)
                .starts_with("<w:r><w:t>Part3</w:t></w:r>")
        );
        assert!(b2[0].span.end <= c2[0].runs[0].run_span.start);
    }

    #[test]
    fn nested_w_ins_preserves_outer_and_inner_wrapper_boundaries() {
        let doc = concat!(
            r#"<w:document xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:pPr><w:pPrChange w:id="90" w:author="Old"><w:pPr><w:rPr><w:ins w:id="91" w:author="Old"/></w:rPr></w:pPr></w:pPrChange></w:pPr>"#,
            r#"<w:ins w:id="1" w:author="Alice">"#,
            r#"<w:r><w:t xml:space="preserve">Outer1 </w:t></w:r>"#,
            r#"<w:ins w:id="2" w:author="Bob">"#,
            r#"<w:r><w:t>Inner</w:t></w:r>"#,
            r#"<w:ins w:id="3" w:author="Carol"><w:r><w:t>Deep</w:t></w:r></w:ins>"#,
            r#"</w:ins>"#,
            r#"<m:oMath><m:r><m:t>x</m:t></m:r><w:ins w:id="92" w:author="Ignored"><m:r><m:t>m</m:t></m:r></w:ins></m:oMath>"#,
            r#"<w:r><w:t xml:space="preserve"> Outer2</w:t></w:r>"#,
            r#"</w:ins>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let clusters =
            extract_editable_clusters_with_opts(doc, idx.paragraphs[0].span, false).unwrap();
        assert_eq!(clusters.len(), 4);

        assert_eq!(clusters[0].combined_text, "Outer1 ");
        assert_eq!(clusters[1].combined_text, "Inner");
        assert_eq!(clusters[2].combined_text, "Deep");
        assert_eq!(clusters[3].combined_text, " Outer2");

        let outer_info = clusters[0].ins_wrapper.as_ref().unwrap();
        assert_eq!(outer_info.open_tag, r#"<w:ins w:id="1" w:author="Alice">"#);
        assert!(
            outer_info
                .ins_span
                .slice(doc)
                .starts_with(r#"<w:ins w:id="1""#)
        );
        assert!(outer_info.ins_span.slice(doc).ends_with("</w:ins>"));
        assert_eq!(
            clusters[3].ins_wrapper.as_ref(),
            Some(outer_info),
            "trailing outer cluster must retain outer <w:ins> span after inner </w:ins>"
        );
        assert_eq!(clusters[3].runs[0].ins_wrapper.as_ref(), Some(outer_info));

        let mid_info = clusters[1].ins_wrapper.as_ref().unwrap();
        assert_eq!(mid_info.open_tag, r#"<w:ins w:id="2" w:author="Bob">"#);
        assert_eq!(
            mid_info.ins_span.slice(doc),
            r#"<w:ins w:id="2" w:author="Bob"><w:r><w:t>Inner</w:t></w:r><w:ins w:id="3" w:author="Carol"><w:r><w:t>Deep</w:t></w:r></w:ins></w:ins>"#
        );

        let deep_info = clusters[2].ins_wrapper.as_ref().unwrap();
        assert_eq!(deep_info.open_tag, r#"<w:ins w:id="3" w:author="Carol">"#);
        assert_eq!(
            deep_info.ins_span.slice(doc),
            r#"<w:ins w:id="3" w:author="Carol"><w:r><w:t>Deep</w:t></w:r></w:ins>"#
        );
    }

    #[test]
    fn precomputed_incoming_complex_fields_match_prefix_scan_across_all_scopes() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0: ignored fldChar inside pPr, del, moveFrom, and mc:Fallback; then opens outer field (no separate yet)
            r#"<w:p>"#,
            r#"<w:pPr><w:rPr><w:fldChar w:fldCharType="begin"/></w:rPr></w:pPr>"#,
            r#"<w:del w:id="1" w:author="A"><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:del>"#,
            r#"<w:moveFrom w:id="2" w:author="A"><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:moveFrom>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>Lead</w:t></w:r></mc:Choice>"#,
            r#"<mc:Fallback><w:r><w:fldChar w:fldCharType="begin"/></w:r></mc:Fallback></mc:AlternateContent>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> IF </w:instrText></w:r>"#,
            r#"</w:p>"#,
            // p1: incoming [false]; opens nested inner field + separate -> stack [false, true]
            // Also contains a textbox with its own isolated multi-paragraph field!
            r#"<w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF A </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:drawing><wp:inline><w:txbxContent>"#,
            r#"<w:p><w:r><w:t>BoxStart</w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>BoxMid</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>BoxEnd</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"</w:txbxContent></wp:inline></w:drawing></w:r>"#,
            r#"</w:p>"#,
            // p2 (body): incoming [false, true]; closes inner field, separates outer -> [true]
            r#"<w:p><w:r><w:t>InnerVal</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p>"#,
            // p3 (body): self-closing empty paragraph inside [true]
            r#"<w:p/>"#,
            // p4 (body): incoming [true]; closes outer field
            r#"<w:p><w:r><w:t>OuterVal</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> After</w:t></w:r></w:p>"#,
            // p5 (body): incoming []
            r#"<w:p><w:r><w:t>Clean</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        assert!(
            idx.incoming_complex_fields
                .windows(2)
                .all(|w| w[0].0 < w[1].0),
            "sparse incoming_complex_fields table must be strictly ascending by para_start"
        );
        assert!(
            idx.incoming_complex_fields
                .iter()
                .all(|(_, stack)| !stack.is_empty()),
            "sparse table must omit empty stacks"
        );

        let mut non_empty_count = 0usize;
        for para in &idx.paragraphs {
            let expected = scan_incoming_complex_fields(doc, para.span.start).unwrap();
            let precomputed = idx.incoming_complex_fields(para.span.start);
            assert_eq!(
                precomputed,
                expected.as_slice(),
                "mismatch for paragraph p{} (in_textbox={})",
                para.index,
                para.in_textbox
            );
            if !precomputed.is_empty() {
                non_empty_count += 1;
            }
            for include_sdt in [false, true] {
                let c_stateless =
                    extract_editable_clusters_with_opts(doc, para.span, include_sdt).unwrap();
                let c_indexed = extract_editable_clusters_with_context(
                    doc,
                    para.span,
                    include_sdt,
                    precomputed,
                )
                .unwrap();
                assert_eq!(c_indexed.len(), c_stateless.len());
                for (a, b) in c_indexed.iter().zip(c_stateless.iter()) {
                    assert_eq!(a.combined_text, b.combined_text);
                    assert_eq!(a.ins_wrapper, b.ins_wrapper);
                    assert_eq!(a.runs.len(), b.runs.len());
                }

                let b_stateless =
                    extract_protected_barriers_with_opts(doc, para.span, include_sdt).unwrap();
                let b_indexed = extract_protected_barriers_with_context(
                    doc,
                    para.span,
                    include_sdt,
                    precomputed,
                )
                .unwrap();
                assert_eq!(b_indexed, b_stateless);
            }
        }
        assert_eq!(non_empty_count, idx.incoming_complex_fields.len());
        assert!(non_empty_count >= 5);
    }

    #[test]
    fn indexed_scan_scales_linearly_with_early_zotero_field_at_2000_paragraphs() {
        let build_doc = |with_early_field: bool| -> String {
            let mut xml = String::with_capacity(260_000);
            xml.push_str(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            );
            if with_early_field {
                xml.push_str(concat!(
                    r#"<w:p><w:r><w:t xml:space="preserve">Intro </w:t></w:r>"#,
                    r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                    r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1"} </w:instrText></w:r>"#,
                    r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                    r#"<w:r><w:t>(Smith, 2020)</w:t></w:r>"#,
                    r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                ));
            } else {
                xml.push_str(r#"<w:p><w:r><w:t>Intro (Smith, 2020)</w:t></w:r></w:p>"#);
            }
            for i in 1..2000 {
                xml.push_str(&format!(
                    r#"<w:p><w:r><w:t>Paragraph number {i} with representative academic prose content.</w:t></w:r></w:p>"#
                ));
            }
            xml.push_str(r#"</w:body></w:document>"#);
            xml
        };

        let doc_no_field = build_doc(false);
        let doc_with_field = build_doc(true);

        let idx_no_field = DocumentIndex::parse(&doc_no_field).unwrap();
        let idx_with_field = DocumentIndex::parse(&doc_with_field).unwrap();
        assert_eq!(idx_with_field.paragraphs.len(), 2000);
        assert!(
            idx_with_field.incoming_complex_fields.is_empty(),
            "single-paragraph Zotero field should leave sparse incoming table empty"
        );

        let scan_all = |doc: &str,
                        idx: &DocumentIndex|
         -> (usize, std::time::Duration, usize, usize) {
            PREFIX_COMPLEX_FIELD_SCANS.with(|c| c.set(0));
            EDITABLE_CLUSTER_XML_BYTES_SCANNED.with(|c| c.set(0));
            let start = std::time::Instant::now();
            let mut total_clusters = 0usize;
            for p in &idx.paragraphs {
                let incoming = idx.incoming_complex_fields(p.span.start);
                let clusters =
                    extract_editable_clusters_with_context(doc, p.span, false, incoming).unwrap();
                total_clusters += clusters.len();
            }
            let elapsed = start.elapsed();
            let prefix_scans = PREFIX_COMPLEX_FIELD_SCANS.with(std::cell::Cell::get);
            let xml_bytes_scanned = EDITABLE_CLUSTER_XML_BYTES_SCANNED.with(std::cell::Cell::get);
            (total_clusters, elapsed, prefix_scans, xml_bytes_scanned)
        };

        // Warm up once, then measure both.
        let _ = scan_all(&doc_no_field, &idx_no_field);
        let (clusters_no_field, dur_no_field, prefix_scans_no_field, bytes_no_field) =
            scan_all(&doc_no_field, &idx_no_field);
        let (clusters_with_field, dur_with_field, prefix_scans_with_field, bytes_with_field) =
            scan_all(&doc_with_field, &idx_with_field);

        assert_eq!(clusters_no_field, 2000);
        assert_eq!(clusters_with_field, 2000);

        let ratio = dur_with_field.as_secs_f64() / dur_no_field.as_secs_f64().max(1e-6);
        eprintln!(
            "indexed_scan_scales_linearly_with_early_zotero_field_at_2000_paragraphs: no_field={dur_no_field:?} (prefix_scans={prefix_scans_no_field}, bytes={bytes_no_field}/{}), with_field={dur_with_field:?} (prefix_scans={prefix_scans_with_field}, bytes={bytes_with_field}/{}), ratio={ratio:.2}x",
            doc_no_field.len(),
            doc_with_field.len(),
        );

        // With precomputed incoming states, neither scan performs prefix rescans and both visit
        // each paragraph's XML bytes at most once in a single linear pass.
        assert_eq!(
            prefix_scans_no_field, 0,
            "indexed scan without early field should perform zero prefix rescans"
        );
        assert_eq!(
            prefix_scans_with_field, 0,
            "indexed scan with early Zotero field should perform zero prefix rescans"
        );
        assert!(
            bytes_no_field > 0 && bytes_no_field <= doc_no_field.len(),
            "expected scanned XML bytes without field ({bytes_no_field}) to be in 1..={}",
            doc_no_field.len()
        );
        assert!(
            bytes_with_field > 0 && bytes_with_field <= doc_with_field.len(),
            "expected scanned XML bytes with early Zotero field ({bytes_with_field}) to be in 1..={}",
            doc_with_field.len()
        );
    }

    #[test]
    fn scan_container_incoming_complex_fields_tracks_multiparagraph_fields_and_skips_plain_containers()
     {
        // Plain container without any fldChar returns empty immediately.
        let plain_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:p>"#,
            r#"<w:txbxContent><w:p><w:r><w:t>Plain A</w:t></w:r></w:p><w:p><w:r><w:t>Plain B</w:t></w:r></w:p></w:txbxContent>"#,
            r#"</w:body></w:document>"#,
        );
        let plain_start = plain_doc.find("<w:txbxContent>").unwrap();
        let plain_end = plain_doc.find("</w:txbxContent>").unwrap() + "</w:txbxContent>".len();
        let plain_res = scan_container_incoming_complex_fields(
            plain_doc,
            ByteSpan {
                start: plain_start,
                end: plain_end,
            },
        )
        .unwrap();
        assert!(plain_res.is_empty());

        // Multi-paragraph complex field inside <w:txbxContent>:
        // p0 opens begin, p1 receives [false] and emits separate, p2 receives [true] and closes end, p3 receives [].
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:p>"#,
            r#"<w:txbxContent>"#,
            r#"<w:p><w:r><w:t>P0 </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF A </w:instrText></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>P1 result</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P2 tail</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> editable</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P3 clean</w:t></w:r></w:p>"#,
            r#"</w:txbxContent>"#,
            r#"</w:body></w:document>"#,
        );
        let c_start = doc.find("<w:txbxContent>").unwrap();
        let c_end = doc.find("</w:txbxContent>").unwrap() + "</w:txbxContent>".len();
        let scanned = scan_container_incoming_complex_fields(
            doc,
            ByteSpan {
                start: c_start,
                end: c_end,
            },
        )
        .unwrap();

        let p1_start = doc[c_start..c_end]
            .find(r#"<w:p><w:r><w:fldChar w:fldCharType="separate""#)
            .unwrap()
            + c_start;
        let p2_start = doc[c_start..c_end]
            .find(r#"<w:p><w:r><w:t>P2 tail"#)
            .unwrap()
            + c_start;
        assert_eq!(
            scanned,
            vec![(p1_start, vec![false]), (p2_start, vec![true])]
        );

        // Invalid span returns SpanError::InvalidSpan.
        let err = scan_container_incoming_complex_fields(
            doc,
            ByteSpan {
                start: doc.len() + 1,
                end: doc.len() + 2,
            },
        )
        .unwrap_err();
        assert!(matches!(err, SpanError::InvalidSpan { .. }));
    }
}
