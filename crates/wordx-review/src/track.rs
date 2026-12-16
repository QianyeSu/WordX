use quick_xml::Reader;
use quick_xml::events::Event;
use wordx_span::{
    ByteSpan, DocumentStats, EditableCluster, InsWrapperInfo, PatchSet, RunBuilder, RunStyle,
    escape_xml_attr, escape_xml_text, space_preserve_attr,
};

/// Rewrites `w:id="..."` in an existing `<w:ins ...>` opening tag to `new_id` so
/// splitting an existing insertion never produces duplicate revision IDs.
pub fn reopen_ins_tag_with_id(open_tag: &str, new_id: u64) -> String {
    if let Some(pos) = open_tag.find("w:id=") {
        let after = &open_tag[pos + "w:id=".len()..];
        let quote = after.chars().next();
        if let Some(q) = quote.filter(|c| *c == '"' || *c == '\'') {
            if let Some(end_rel) = after[1..].find(q) {
                let id_end = pos + "w:id=".len() + 1 + end_rel + 1;
                let mut out = String::with_capacity(open_tag.len() + 8);
                out.push_str(&open_tag[..pos]);
                out.push_str(&format!(r#"w:id="{new_id}""#));
                out.push_str(&open_tag[id_end..]);
                return out;
            }
        }
    }
    if let Some(gt) = open_tag.rfind('>') {
        let mut out = String::with_capacity(open_tag.len() + 16);
        out.push_str(&open_tag[..gt]);
        out.push_str(&format!(r#" w:id="{new_id}">"#));
        return out;
    }
    open_tag.to_string()
}

/// Collapses empty `<w:ins ...></w:ins>` wrappers when a split edit lands right
/// at the start or end boundary of an enclosing `<w:ins>`.
pub fn finalize_split_ins_patch(
    ins: Option<&InsWrapperInfo>,
    mut start: usize,
    mut end: usize,
    xml: &mut String,
    trailing_reopen_tag: Option<&str>,
) -> ByteSpan {
    if let Some(ins) = ins {
        if start == ins.ins_span.start + ins.open_tag.len() && xml.starts_with("</w:ins>") {
            xml.drain(.."</w:ins>".len());
            start = ins.ins_span.start;
        }
        if let Some(reopen) = trailing_reopen_tag {
            if end + "</w:ins>".len() == ins.ins_span.end && xml.ends_with(reopen) {
                let new_len = xml.len() - reopen.len();
                xml.truncate(new_len);
                end = ins.ins_span.end;
            }
        }
    }
    ByteSpan { start, end }
}

/// Builds Track Changes `<w:ins>` and `<w:del>` wrappers with explicit author,
/// ISO-8601 timestamp, and monotonically increasing `w:id`.
#[derive(Debug, Clone)]
pub struct TrackChangeBuilder {
    pub author: String,
    pub date_iso: String,
    next_id: u64,
}

impl TrackChangeBuilder {
    pub fn new(
        author: impl Into<String>,
        date_iso: impl Into<String>,
        max_existing_id: u64,
    ) -> Self {
        Self {
            author: author.into(),
            date_iso: date_iso.into(),
            next_id: max_existing_id + 1,
        }
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Wraps `<w:r>` runs inside `<w:ins ...>`. Rejects direct `<m:oMath>` children
    /// because WordprocessingML expects `<m:oMath>` as direct child of `<w:p>`.
    pub fn wrap_insertion(&mut self, runs_xml: &str) -> Result<String, crate::ReviewError> {
        if runs_xml.contains("<m:oMath") {
            return Err(crate::ReviewError::IllegalMathInRevision);
        }
        let id = self.alloc_id();
        let author = escape_xml_attr(&self.author);
        let date = escape_xml_attr(&self.date_iso);
        Ok(format!(
            r#"<w:ins w:id="{id}" w:author="{author}" w:date="{date}">{runs_xml}</w:ins>"#
        ))
    }

    /// Wraps `<w:r>` runs (which should contain `<w:delText>`) inside `<w:del ...>`.
    pub fn wrap_deletion(&mut self, runs_xml: &str) -> Result<String, crate::ReviewError> {
        if runs_xml.contains("<m:oMath") {
            return Err(crate::ReviewError::IllegalMathInRevision);
        }
        let id = self.alloc_id();
        let author = escape_xml_attr(&self.author);
        let date = escape_xml_attr(&self.date_iso);
        Ok(format!(
            r#"<w:del w:id="{id}" w:author="{author}" w:date="{date}">{runs_xml}</w:del>"#
        ))
    }
}

#[inline]
pub(crate) fn build_run_with_rpr_xml(rpr_xml: Option<&str>, text: &str, is_del: bool) -> String {
    let rpr = rpr_xml.unwrap_or("");
    let tag = if is_del { "w:delText" } else { "w:t" };
    let space_attr = space_preserve_attr(text);
    let escaped = escape_xml_text(text);
    format!("<w:r>{rpr}<{tag}{space_attr}>{escaped}</{tag}></w:r>")
}

pub(crate) fn emit_cluster_slice(
    cluster: &EditableCluster,
    run_offsets: &[(usize, usize)],
    from: usize,
    to: usize,
    is_del: bool,
) -> String {
    if from >= to {
        return String::new();
    }
    let mut out = String::new();
    for (idx, run) in cluster.runs.iter().enumerate() {
        let (rs, re) = run_offsets[idx];
        let ov_s = from.max(rs);
        let ov_e = to.min(re);
        if ov_s < ov_e {
            let sub = &run.text[(ov_s - rs)..(ov_e - rs)];
            if !sub.is_empty() {
                out.push_str(&build_run_with_rpr_xml(run.rpr_xml.as_deref(), sub, is_del));
            }
        }
    }
    out
}

fn max_rev_id_in_fragment(xml: &str) -> u64 {
    if xml.is_empty() {
        return 0;
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0u64;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if matches!(
                    e.name().as_ref(),
                    "w:ins"
                        | "w:del"
                        | "w:moveFrom"
                        | "w:moveTo"
                        | "w:rPrChange"
                        | "w:pPrChange"
                        | "w:sectPrChange"
                        | "w:tblPrChange"
                        | "w:tcPrChange"
                        | "w:trPrChange"
                        | "w:tblGridChange"
                        | "w:moveFromRangeStart"
                        | "w:moveToRangeStart"
                ) =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == "w:id" {
                        if let Ok(n) = attr.value.parse::<u64>() {
                            max_id = max_id.max(n);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    max_id
}

pub(crate) fn alloc_rev_id_or_seed(
    tb: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut Option<u64>,
    doc_xml: &str,
    extra_xml: &str,
) -> u64 {
    if let Some(tb) = tb {
        return tb.alloc_id();
    }
    let next = fallback_next_id.get_or_insert_with(|| {
        let doc_max = DocumentStats::scan_streaming(doc_xml.as_bytes())
            .map(|s| s.revision_max_id)
            .unwrap_or(0);
        doc_max.max(max_rev_id_in_fragment(extra_xml)) + 1
    });
    let id = *next;
    *next += 1;
    id
}

/// Replaces a run sub-range inside an existing `<w:ins>` wrapper with `middle_xml`
/// (sitting outside `<w:ins>`), closing the original wrapper before `middle_xml`
/// unless replacement begins at the start of `<w:ins>` and reopening with a fresh
/// `w:id` after `middle_xml` unless replacement reaches the end of `<w:ins>`.
pub(crate) fn wrap_split_ins_single_replacement(
    ins: &InsWrapperInfo,
    first_run_start: usize,
    last_run_end: usize,
    prefix_xml: &str,
    middle_xml: &str,
    suffix_xml: &str,
    alloc_id: impl FnOnce() -> u64,
) -> (ByteSpan, String) {
    let at_ins_start =
        prefix_xml.is_empty() && first_run_start == ins.ins_span.start + ins.open_tag.len();
    let at_ins_end = suffix_xml.is_empty() && last_run_end + "</w:ins>".len() == ins.ins_span.end;
    let patch_start = if at_ins_start {
        ins.ins_span.start
    } else {
        first_run_start
    };
    let patch_end = if at_ins_end {
        ins.ins_span.end
    } else {
        last_run_end
    };
    let mut out = String::new();
    if !at_ins_start {
        out.push_str(prefix_xml);
        out.push_str("</w:ins>");
    }
    out.push_str(middle_xml);
    if !at_ins_end {
        out.push_str(&reopen_ins_tag_with_id(&ins.open_tag, alloc_id()));
        out.push_str(suffix_xml);
    }
    (
        ByteSpan {
            start: patch_start,
            end: patch_end,
        },
        out,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn patch_multi_split_in_ins<F>(
    cluster: &EditableCluster,
    run_offsets: &[(usize, usize)],
    ins: &InsWrapperInfo,
    first_idx: usize,
    last_idx: usize,
    ranges: &[(usize, usize)],
    mut tb: Option<&mut TrackChangeBuilder>,
    fallback_next_id: &mut u64,
    mut emit_replacement: F,
    patches: &mut PatchSet,
) -> Result<(), crate::ReviewError>
where
    F: FnMut(
        usize,
        (usize, usize),
        Option<&mut TrackChangeBuilder>,
    ) -> Result<String, crate::ReviewError>,
{
    let first_run = &cluster.runs[first_idx];
    let last_run = &cluster.runs[last_idx];
    let span_start_offset = run_offsets[first_idx].0;
    let span_end_offset = run_offsets[last_idx].1.min(cluster.combined_text.len());
    let first_m_start = ranges.first().unwrap().0;
    let last_m_end = ranges.last().unwrap().1;

    let at_ins_start = first_m_start == span_start_offset
        && first_run.run_span.start == ins.ins_span.start + ins.open_tag.len();
    let at_ins_end = last_m_end == span_end_offset
        && last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end;
    let patch_start = if at_ins_start {
        ins.ins_span.start
    } else {
        first_run.run_span.start
    };
    let patch_end = if at_ins_end {
        ins.ins_span.end
    } else {
        last_run.run_span.end
    };

    let mut alloc_id = |tb_opt: Option<&mut TrackChangeBuilder>| -> u64 {
        if let Some(t) = tb_opt {
            t.alloc_id()
        } else {
            let id = *fallback_next_id;
            *fallback_next_id += 1;
            id
        }
    };

    let mut rebuilt = String::new();
    let mut cursor = span_start_offset;
    let mut ins_open = !at_ins_start;

    for (idx, &(m_start, m_end)) in ranges.iter().enumerate() {
        let seg_before = emit_cluster_slice(cluster, run_offsets, cursor, m_start, false);
        if !seg_before.is_empty() {
            if !ins_open {
                let id = alloc_id(tb.as_deref_mut());
                rebuilt.push_str(&reopen_ins_tag_with_id(&ins.open_tag, id));
                ins_open = true;
            }
            rebuilt.push_str(&seg_before);
        }
        if ins_open {
            rebuilt.push_str("</w:ins>");
            ins_open = false;
        }
        rebuilt.push_str(&emit_replacement(idx, (m_start, m_end), tb.as_deref_mut())?);
        cursor = m_end;
    }

    let tail = emit_cluster_slice(cluster, run_offsets, cursor, span_end_offset, false);
    if !tail.is_empty() {
        if !ins_open {
            let id = alloc_id(tb.as_deref_mut());
            rebuilt.push_str(&reopen_ins_tag_with_id(&ins.open_tag, id));
            ins_open = true;
        }
        rebuilt.push_str(&tail);
    }
    if !at_ins_end && !ins_open {
        let id = alloc_id(tb.as_deref_mut());
        rebuilt.push_str(&reopen_ins_tag_with_id(&ins.open_tag, id));
    } else if at_ins_end && ins_open {
        rebuilt.push_str("</w:ins>");
    }

    patches.replace(
        ByteSpan {
            start: patch_start,
            end: patch_end,
        },
        rebuilt,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_split_ins_marker_patch(
    ins: Option<&InsWrapperInfo>,
    span: ByteSpan,
    lead_run_xml: &str,
    start_marker_xml: &str,
    mid_run_xml: &str,
    end_marker_xml: &str,
    tail_run_xml: &str,
    mut next_rev_id: u64,
) -> (ByteSpan, String) {
    let mut rebuilt = String::new();
    rebuilt.push_str(lead_run_xml);
    if ins.is_some() {
        rebuilt.push_str("</w:ins>");
    }
    rebuilt.push_str(start_marker_xml);
    if let Some(ins) = ins {
        rebuilt.push_str(&reopen_ins_tag_with_id(&ins.open_tag, next_rev_id));
        next_rev_id += 1;
    }
    rebuilt.push_str(mid_run_xml);
    if ins.is_some() {
        rebuilt.push_str("</w:ins>");
    }
    rebuilt.push_str(end_marker_xml);
    let mut trailing_reopen: Option<String> = None;
    if let Some(ins) = ins {
        let reopen_tail = reopen_ins_tag_with_id(&ins.open_tag, next_rev_id);
        rebuilt.push_str(&reopen_tail);
        trailing_reopen = Some(reopen_tail);
    }
    if !tail_run_xml.is_empty() {
        rebuilt.push_str(tail_run_xml);
        trailing_reopen = None;
    }
    let patch_span = finalize_split_ins_patch(
        ins,
        span.start,
        span.end,
        &mut rebuilt,
        trailing_reopen.as_deref(),
    );
    (patch_span, rebuilt)
}

#[inline]
pub(crate) fn cluster_byte_span(cluster: &EditableCluster) -> ByteSpan {
    ByteSpan {
        start: cluster.runs.first().unwrap().run_span.start,
        end: cluster.runs.last().unwrap().run_span.end,
    }
}

#[inline]
pub(crate) fn cluster_base_rpr(cluster: &EditableCluster, fallback: &RunStyle) -> String {
    cluster
        .runs
        .first()
        .and_then(|r| r.rpr_xml.clone())
        .unwrap_or_else(|| RunBuilder::from_style("", fallback).build_rpr_xml())
}

pub(crate) fn build_cluster_edit_replacement(
    cluster: &EditableCluster,
    base_rpr: &str,
    local_edits: &[(usize, usize, String, String)],
    track_changes: bool,
    tb: &mut TrackChangeBuilder,
) -> Result<(ByteSpan, String), crate::ReviewError> {
    let span = cluster_byte_span(cluster);
    let hay = &cluster.combined_text;
    if track_changes {
        let mut xml = String::new();
        let mut last_reopen: Option<String> = None;
        let mut c = 0usize;
        for (s, e, before, after) in local_edits {
            if *s > c {
                let seg = &hay[c..*s];
                xml.push_str(&build_run_with_rpr_xml(Some(base_rpr), seg, false));
            }
            if cluster.ins_wrapper.is_some() {
                xml.push_str("</w:ins>");
            }
            let del_run = build_run_with_rpr_xml(Some(base_rpr), before, true);
            xml.push_str(&tb.wrap_deletion(&del_run)?);
            let ins_run = build_run_with_rpr_xml(Some(base_rpr), after, false);
            xml.push_str(&tb.wrap_insertion(&ins_run)?);
            if let Some(ref ins) = cluster.ins_wrapper {
                let reopen = reopen_ins_tag_with_id(&ins.open_tag, tb.alloc_id());
                xml.push_str(&reopen);
                last_reopen = Some(reopen);
            }
            c = *e;
        }
        if c < hay.len() {
            let tail = &hay[c..];
            xml.push_str(&build_run_with_rpr_xml(Some(base_rpr), tail, false));
            last_reopen = None;
        }
        let patch_span = finalize_split_ins_patch(
            cluster.ins_wrapper.as_ref(),
            span.start,
            span.end,
            &mut xml,
            last_reopen.as_deref(),
        );
        Ok((patch_span, xml))
    } else {
        let mut new_text = String::with_capacity(hay.len());
        let mut cursor = 0usize;
        for (s, e, _, after) in local_edits {
            new_text.push_str(&hay[cursor..*s]);
            new_text.push_str(after);
            cursor = *e;
        }
        new_text.push_str(&hay[cursor..]);
        Ok((
            span,
            build_run_with_rpr_xml(Some(base_rpr), &new_text, false),
        ))
    }
}

pub(crate) fn patch_cluster_deletion(
    cluster: &EditableCluster,
    patches: &mut PatchSet,
    tb: &mut TrackChangeBuilder,
) -> Result<bool, crate::ReviewError> {
    if cluster.runs.is_empty() {
        return Ok(false);
    }
    let mut del_runs = String::new();
    for r in &cluster.runs {
        del_runs.push_str(&build_run_with_rpr_xml(r.rpr_xml.as_deref(), &r.text, true));
    }
    let del_xml = tb.wrap_deletion(&del_runs)?;

    let first = cluster.runs.first().unwrap();
    let last = cluster.runs.last().unwrap();
    if let Some(ins) = &cluster.ins_wrapper {
        let (span, repl) = wrap_split_ins_single_replacement(
            ins,
            first.run_span.start,
            last.run_span.end,
            "",
            &del_xml,
            "",
            || tb.alloc_id(),
        );
        patches.replace(span, repl);
    } else {
        patches.replace(
            ByteSpan {
                start: first.run_span.start,
                end: last.run_span.end,
            },
            del_xml,
        );
    }
    Ok(true)
}

#[cfg(test)]
pub(crate) fn has_empty_ins_wrapper(xml: &str) -> bool {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut just_opened_ins = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return false,
            Ok(Event::Start(ref e)) => {
                just_opened_ins = e.name().as_ref() == "w:ins";
            }
            Ok(Event::End(ref e)) => {
                if just_opened_ins && e.name().as_ref() == "w:ins" {
                    return true;
                }
                just_opened_ins = false;
            }
            Ok(Event::Text(ref t)) => {
                if !t.as_ref().bytes().all(|b| b.is_ascii_whitespace()) {
                    just_opened_ins = false;
                }
            }
            Ok(_) => {
                just_opened_ins = false;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn assert_clean_ins_xml(xml: &str, label: &str) -> wordx_span::DocumentIndex {
    wordx_span::verify_well_formed_xml(xml)
        .unwrap_or_else(|e| panic!("{label} malformed XML: {e}\n{xml}"));
    assert!(
        !has_empty_ins_wrapper(xml),
        "{label} emitted empty <w:ins></w:ins>: {xml}"
    );
    let idx = wordx_span::DocumentIndex::parse(xml).unwrap();
    assert!(
        idx.revision_stats.duplicate_rev_ids.is_empty(),
        "{label} duplicate rev IDs: {:?}\n{xml}",
        idx.revision_stats.duplicate_rev_ids
    );
    idx
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_span::{DocumentIndex, extract_editable_clusters};

    #[test]
    fn patch_cluster_deletion_inside_partial_ins_allocates_unique_rev_ids() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
            r#"<w:ins w:id="7" w:author="Alice" w:date="2026-12-01T00:00:00Z">"#,
            r#"<w:r><w:t xml:space="preserve">head </w:t></w:r>"#,
            r#"<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t>middle</w:t></w:r>"#,
            r#"<m:oMath><m:r><m:t>y</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t xml:space="preserve"> tail</w:t></w:r>"#,
            r#"</w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let clusters = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(clusters.len(), 3);
        let mut patches = PatchSet::new();
        let mut tb =
            TrackChangeBuilder::new("Bob", "2026-12-02T00:00:00Z", idx.revision_stats.max_id);
        patch_cluster_deletion(&clusters[1], &mut patches, &mut tb).unwrap();
        let updated = patches.apply(doc).unwrap();
        assert_clean_ins_xml(&updated, "patch_cluster_deletion");
    }
}
