use wordx_span::{
    ByteSpan, EditableCluster, InsWrapperInfo, PatchSet, RunBuilder, RunStyle, escape_xml_attr,
    escape_xml_text, space_preserve_attr,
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
        let at_start = first.run_span.start == ins.ins_span.start + ins.open_tag.len();
        let at_end = last.run_span.end + "</w:ins>".len() == ins.ins_span.end;
        let s = if at_start {
            ins.ins_span.start
        } else {
            first.run_span.start
        };
        let e = if at_end {
            ins.ins_span.end
        } else {
            last.run_span.end
        };
        let mut repl = String::new();
        if !at_start {
            repl.push_str("</w:ins>");
        }
        repl.push_str(&del_xml);
        if !at_end {
            repl.push_str(&ins.open_tag);
        }
        patches.replace(ByteSpan { start: s, end: e }, repl);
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
