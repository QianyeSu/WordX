use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, SpanError};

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
    if para_span.end > doc_xml.len() || para_span.start > para_span.end {
        return Err(SpanError::InvalidSpan {
            start: para_span.start,
            end: para_span.end,
            len: doc_xml.len(),
        });
    }

    let base = para_span.start;
    let para_xml = para_span.slice(doc_xml);
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut clusters: Vec<EditableCluster> = Vec::new();
    let mut cur_runs: Vec<EditableRun> = Vec::new();
    let mut cur_ins: Option<(usize, String, Vec<usize>)> = None; // (abs_start, open_tag, cluster_indices)

    let mut p_depth = 0usize;
    let mut del_depth = 0usize;
    let mut math_depth = 0usize;
    let mut sdt_depth = 0usize;
    let mut sdt_pr_depth = 0usize;
    let mut sdt_citation_stack: Vec<bool> = Vec::new();
    let mut fld_simple_depth = 0usize;
    let mut embedded_depth = 0usize;
    let mut complex_field_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut fallback_depth = 0usize;

    let sdt_allows_edit = |sdt_depth: usize, sdt_pr_depth: usize, cites: &[bool]| -> bool {
        sdt_depth == 0 || (include_sdt && sdt_pr_depth == 0 && !cites.iter().any(|&c| c))
    };

    struct ActiveRun {
        abs_start: usize,
        rpr_start: Option<usize>,
        rpr_xml: Option<String>,
        text: String,
        has_wt: bool,
        wt_count: usize,
        has_barrier: bool,
        fld_begin: bool,
        fld_end: bool,
    }
    let mut active_run: Option<ActiveRun> = None;
    let mut in_wt = false;

    let flush_cluster =
        |clusters: &mut Vec<EditableCluster>,
         cur_runs: &mut Vec<EditableRun>,
         cur_ins: &mut Option<(usize, String, Vec<usize>)>| {
            if cur_runs.is_empty() {
                return;
            }
            let combined_text: String = cur_runs.iter().map(|r| r.text.as_str()).collect();
            let wrapper = cur_ins.as_ref().map(|(s, tag, _)| InsWrapperInfo {
                ins_span: ByteSpan { start: *s, end: *s },
                open_tag: tag.clone(),
            });
            let idx = clusters.len();
            clusters.push(EditableCluster {
                runs: std::mem::take(cur_runs),
                combined_text,
                ins_wrapper: wrapper,
            });
            if let Some((_, _, indices)) = cur_ins.as_mut() {
                indices.push(idx);
            }
        };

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
                match qn.as_ref() {
                    "w:proofErr" | "w:noProof" => {}
                    "w:p" => {
                        p_depth += 1;
                    }
                    "w:pPr" if p_depth == 1 && embedded_depth == 0 => {
                        ppr_depth += 1;
                    }
                    "w:del" | "w:moveFrom"
                        if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 =>
                    {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        del_depth += 1;
                    }
                    "w:hyperlink" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                    }
                    "m:oMath" | "m:oMathPara"
                        if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 =>
                    {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        math_depth += 1;
                    }
                    "w:sdt" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        sdt_depth += 1;
                        sdt_citation_stack.push(false);
                    }
                    "w:sdtPr" | "w:sdtEndPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0 =>
                    {
                        sdt_pr_depth += 1;
                    }
                    "w:tag" if sdt_pr_depth > 0 && embedded_depth == 0 => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:val" {
                                let v = attr.value.to_ascii_uppercase();
                                if v.contains("MENDELEY")
                                    || v.contains("ZOTERO")
                                    || v.contains("CITATION")
                                {
                                    if let Some(last) = sdt_citation_stack.last_mut() {
                                        *last = true;
                                    }
                                }
                            }
                        }
                    }
                    "w:fldSimple" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        fld_simple_depth += 1;
                    }
                    "w:drawing" | "w:pict" | "w:object" if p_depth == 1 && ppr_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        }
                        embedded_depth += 1;
                    }
                    "w:ins"
                        if p_depth == 1
                            && ppr_depth == 0
                            && del_depth == 0
                            && math_depth == 0
                            && sdt_allows_edit(sdt_depth, sdt_pr_depth, &sdt_citation_stack)
                            && fld_simple_depth == 0
                            && embedded_depth == 0
                            && complex_field_depth == 0 =>
                    {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        cur_ins = Some((
                            base + ev_start,
                            para_xml[ev_start..ev_end].to_string(),
                            Vec::new(),
                        ));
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
                        active_run = Some(ActiveRun {
                            abs_start: base + ev_start,
                            rpr_start: None,
                            rpr_xml: None,
                            text: String::new(),
                            has_wt: false,
                            wt_count: 0,
                            has_barrier: false,
                            fld_begin: false,
                            fld_end: false,
                        });
                    }
                    "w:rPr" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.rpr_start = Some(ev_start);
                        }
                    }
                    "w:t" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.has_wt = true;
                            r.wt_count += 1;
                            in_wt = true;
                        }
                    }
                    "w:fldChar" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:fldCharType" {
                                    match a.value.as_ref() {
                                        "begin" => r.fld_begin = true,
                                        "end" => r.fld_end = true,
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    "w:instrText"
                    | "w:tab"
                    | "w:br"
                    | "w:cr"
                    | "w:noBreakHyphen"
                    | "w:softHyphen"
                    | "w:sym"
                    | "w:commentReference"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                        if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        }
                    }
                    "w:commentRangeStart" | "w:commentRangeEnd"
                        if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 =>
                    {
                        if let Some(r) = active_run.as_mut() {
                            r.has_barrier = true;
                        } else {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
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
                        "w:drawing" | "w:pict" | "w:object" => {
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                            }
                        }
                        "w:tag" if sdt_pr_depth > 0 && embedded_depth == 0 => {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "w:val" {
                                    let v = attr.value.to_ascii_uppercase();
                                    if v.contains("MENDELEY")
                                        || v.contains("ZOTERO")
                                        || v.contains("CITATION")
                                    {
                                        if let Some(last) = sdt_citation_stack.last_mut() {
                                            *last = true;
                                        }
                                    }
                                }
                            }
                        }
                        "w:proofErr" | "w:noProof" => {}
                        "w:rPr" if embedded_depth == 0 => {
                            if let Some(r) = active_run.as_mut() {
                                r.rpr_xml = Some(para_xml[ev_start..ev_end].to_string());
                            }
                        }
                        "w:t" if embedded_depth == 0 => {
                            if let Some(r) = active_run.as_mut() {
                                r.has_wt = true;
                                r.wt_count += 1;
                            }
                        }
                        "w:fldChar" if embedded_depth == 0 => {
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "w:fldCharType" {
                                        match a.value.as_ref() {
                                            "begin" => r.fld_begin = true,
                                            "end" => r.fld_end = true,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        "w:tab"
                        | "w:br"
                        | "w:cr"
                        | "w:noBreakHyphen"
                        | "w:softHyphen"
                        | "w:sym"
                        | "w:commentReference"
                        | "w:commentRangeStart"
                        | "w:commentRangeEnd"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                            if embedded_depth == 0 =>
                        {
                            if let Some(r) = active_run.as_mut() {
                                r.has_barrier = true;
                            } else {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                            }
                        }
                        "w:fldSimple" | "w:del" | "w:moveFrom" | "w:hyperlink" | "m:oMath"
                            if embedded_depth == 0 =>
                        {
                            flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        }
                        _ => {}
                    }
                }
            }
            Event::Text(ref e)
                if in_wt
                    && fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && embedded_depth == 0 =>
            {
                if let Some(r) = active_run.as_mut() {
                    r.text.push_str(&e.xml10_content());
                }
            }
            Event::GeneralRef(ref e)
                if in_wt
                    && fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && embedded_depth == 0 =>
            {
                if let Some(r) = active_run.as_mut() {
                    if let Ok(t) = crate::decode_general_ref(e) {
                        r.text.push_str(&t);
                    }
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
                            flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        }
                        p_depth = p_depth.saturating_sub(1);
                    }
                    "w:pPr" if p_depth == 1 && embedded_depth == 0 => {
                        ppr_depth = ppr_depth.saturating_sub(1);
                    }
                    "w:del" | "w:moveFrom"
                        if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 =>
                    {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:hyperlink" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                    }
                    "m:oMath" | "m:oMathPara"
                        if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 =>
                    {
                        math_depth = math_depth.saturating_sub(1);
                    }
                    "w:sdtPr" | "w:sdtEndPr"
                        if p_depth == 1
                            && ppr_depth == 0
                            && sdt_depth > 0
                            && embedded_depth == 0 =>
                    {
                        sdt_pr_depth = sdt_pr_depth.saturating_sub(1);
                    }
                    "w:sdt" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        sdt_depth = sdt_depth.saturating_sub(1);
                        sdt_citation_stack.pop();
                    }
                    "w:fldSimple" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        fld_simple_depth = fld_simple_depth.saturating_sub(1);
                    }
                    "w:drawing" | "w:pict" | "w:object" if p_depth == 1 && ppr_depth == 0 => {
                        embedded_depth = embedded_depth.saturating_sub(1);
                    }
                    "w:t" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        in_wt = false;
                    }
                    "w:rPr" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.as_mut() {
                            if let Some(rs) = r.rpr_start.take() {
                                r.rpr_xml = Some(para_xml[rs..ev_end].to_string());
                            }
                        }
                    }
                    "w:r" if p_depth == 1 && ppr_depth == 0 && embedded_depth == 0 => {
                        if let Some(r) = active_run.take() {
                            if r.fld_begin {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                                complex_field_depth += 1;
                            } else if r.fld_end {
                                flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                                complex_field_depth = complex_field_depth.saturating_sub(1);
                            } else if complex_field_depth == 0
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
                                flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                            }
                        }
                    }
                    "w:ins"
                        if p_depth == 1
                            && ppr_depth == 0
                            && del_depth == 0
                            && embedded_depth == 0 =>
                    {
                        flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
                        if let Some((abs_start, open_tag, indices)) = cur_ins.take() {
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
                    _ => {}
                }
            }
            _ => {}
        }
    }

    flush_cluster(&mut clusters, &mut cur_runs, &mut cur_ins);
    Ok(clusters)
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
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].combined_text, "Adaptive circulation weakens");
        assert_eq!(clusters[0].runs.len(), 4);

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
}
