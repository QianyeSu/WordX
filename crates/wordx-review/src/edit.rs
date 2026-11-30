use chrono::Utc;
use serde::{Deserialize, Serialize};
use wordx_cite::detect_citations;
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, EditableRun, ParagraphSpan, PatchSet,
    RunStyle, escape_xml_text, extract_editable_clusters, extract_para_style_template,
    inject_ppr_revision_marker, space_preserve_attr,
};

use crate::rich::{RichMode, compile_inline_xml};
use crate::{ReviewError, TrackChangeBuilder};

/// Selects a target paragraph by index (`p12` or `12`), stable `w14:paraId` (`id:HEX`),
/// Word bookmark name (`bm:NAME`), or unique anchor substring.
#[derive(Debug, Clone)]
pub enum ParaSelector {
    Index(usize),
    ParaId(String),
    Bookmark(String),
    Anchor(String),
}

impl ParaSelector {
    pub fn from_args(para: Option<&str>, anchor: Option<&str>) -> Result<Self, ReviewError> {
        match (para, anchor) {
            (Some(p), None) => {
                let t = p.trim();
                if let Some(id_hex) = t.strip_prefix("id:") {
                    let clean = id_hex.trim();
                    if clean.is_empty() {
                        return Err(ReviewError::Edit("empty w14:paraId after 'id:'".into()));
                    }
                    return Ok(Self::ParaId(clean.to_string()));
                }
                if let Some(bm_name) = t.strip_prefix("bm:") {
                    let clean = bm_name.trim();
                    if clean.is_empty() {
                        return Err(ReviewError::Edit("empty bookmark name after 'bm:'".into()));
                    }
                    return Ok(Self::Bookmark(clean.to_string()));
                }
                let idx = t
                    .trim_start_matches('p')
                    .parse::<usize>()
                    .map_err(|_| ReviewError::Edit(format!("invalid paragraph selector '{p}' (expected pN, id:HEX, or bm:NAME)")))?;
                Ok(Self::Index(idx))
            }
            (None, Some(a)) => {
                if a.trim().is_empty() {
                    return Err(ReviewError::Edit("anchor text cannot be empty".to_string()));
                }
                Ok(Self::Anchor(a.to_string()))
            }
            (Some(_), Some(_)) => Err(ReviewError::Edit(
                "specify either --para or --anchor, not both".to_string(),
            )),
            (None, None) => Err(ReviewError::Edit(
                "must specify either --para <pN> or --anchor <text>".to_string(),
            )),
        }
    }
}

/// Options governing surgical edits.
#[derive(Debug, Clone)]
pub struct EditOptions {
    pub track_changes: bool,
    pub author: String,
    pub date_iso: Option<String>,
    pub mode: RichMode,
    pub allow_citation_delete: bool,
}

impl EditOptions {
    pub fn resolved_date(&self) -> String {
        self.date_iso
            .clone()
            .unwrap_or_else(|| Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
    }
}

/// Summary returned after an edit operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditReport {
    pub action: String,
    pub para_idx: usize,
    pub replacements: usize,
    pub track_changes: bool,
}

/// Resolves a paragraph selector against `DocumentIndex`.
pub fn resolve_paragraph<'a>(
    index: &'a DocumentIndex,
    selector: &ParaSelector,
) -> Result<&'a ParagraphSpan, ReviewError> {
    match selector {
        ParaSelector::Index(i) => index
            .paragraphs
            .get(*i)
            .ok_or_else(|| ReviewError::Edit(format!("paragraph index p{i} out of range (0..{})", index.paragraphs.len()))),
        ParaSelector::ParaId(hex) => index
            .paragraphs
            .iter()
            .find(|p| {
                p.para_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(hex))
            })
            .ok_or_else(|| ReviewError::Edit(format!("no paragraph found with w14:paraId '{hex}'"))),
        ParaSelector::Bookmark(name) => {
            let bm = index
                .bookmarks
                .iter()
                .find(|b| b.name == *name)
                .ok_or_else(|| ReviewError::Edit(format!("bookmark '{name}' not found")))?;
            let pidx = bm.para_idx.ok_or_else(|| {
                ReviewError::Edit(format!("bookmark '{name}' is not inside a paragraph"))
            })?;
            index
                .paragraphs
                .get(pidx)
                .ok_or_else(|| ReviewError::Edit(format!("bookmark '{name}' paragraph index out of range")))
        }
        ParaSelector::Anchor(needle) => {
            let matches: Vec<&ParagraphSpan> = index
                .paragraphs
                .iter()
                .filter(|p| p.final_text.contains(needle.as_str()))
                .collect();
            match matches.len() {
                0 => Err(ReviewError::Edit(format!(
                    "anchor '{needle}' matched 0 paragraphs"
                ))),
                1 => Ok(matches[0]),
                n => {
                    let ids: Vec<String> = matches.iter().take(6).map(|p| format!("p{}", p.index)).collect();
                    Err(ReviewError::Edit(format!(
                        "anchor '{needle}' matched {n} paragraphs ({}); narrow the anchor or use --para",
                        ids.join(", ")
                    )))
                }
            }
        }
    }
}

fn build_run_with_rpr(rpr_xml: Option<&str>, text: &str, is_del: bool) -> String {
    let rpr = rpr_xml.unwrap_or("");
    let tag = if is_del { "w:delText" } else { "w:t" };
    let space_attr = space_preserve_attr(text);
    let escaped = escape_xml_text(text);
    format!("<w:r>{rpr}<{tag}{space_attr}>{escaped}</{tag}></w:r>")
}

/// Surgically replaces `old_text` inside the selected paragraph while keeping
/// Zotero/EndNote fields, equations, figures, and untouched runs byte-identical.
pub fn edit_replace_text(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    if old_text.is_empty() {
        return Err(ReviewError::Edit("old_text cannot be empty".to_string()));
    }

    let para = resolve_paragraph(index, selector)?;
    let clusters = extract_editable_clusters(doc_xml, para.span)?;
    let tpl = extract_para_style_template(para.span.slice(doc_xml));
    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.author,
            opts.resolved_date(),
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    let mut patches = PatchSet::new();
    let mut count = 0usize;

    'cluster_loop: for cluster in &clusters {
        let hay = &cluster.combined_text;
        let mut search_from = 0usize;

        // Collect all non-overlapping matches inside this cluster first,
        // checking that multiple matches in one cluster don't overlap runs.
        let mut match_ranges: Vec<(usize, usize)> = Vec::new();
        while let Some(rel) = hay[search_from..].find(old_text) {
            let m_start = search_from + rel;
            let m_end = m_start + old_text.len();
            match_ranges.push((m_start, m_end));
            search_from = m_end;
            if !replace_all {
                break;
            }
        }

        if match_ranges.is_empty() {
            continue;
        }

        // Map cluster run byte offsets in combined_text.
        let mut run_offsets: Vec<(usize, usize)> = Vec::with_capacity(cluster.runs.len());
        let mut acc = 0usize;
        for r in &cluster.runs {
            let next = acc + r.text.len();
            run_offsets.push((acc, next));
            acc = next;
        }

        // Group matches by run span; if two matches touch the same boundary run,
        // rebuild the whole cluster cleanly via a single PatchOp on the cluster span.
        if match_ranges.len() == 1 {
            let (m_start, m_end) = match_ranges[0];
            let (span, replacement) = build_single_cluster_replacement(
                cluster,
                &run_offsets,
                m_start,
                m_end,
                new_text,
                &tpl.run_style,
                opts.mode,
                tb.as_mut(),
            )?;
            patches.replace(span, replacement);
            count += 1;
        } else {
            // Multiple matches inside the same cluster: rebuild across the cluster's runs.
            let first_run = &cluster.runs[0];
            let last_run = cluster.runs.last().unwrap();
            let mut rebuilt = String::new();
            let mut cursor = 0usize;

            if let Some(ins) = &cluster.ins_wrapper {
                // Close outer <w:ins> only if we need tracked <w:del> or <m:oMath> splitting.
                if opts.track_changes {
                    for (m_start, m_end) in &match_ranges {
                        let seg_before = &hay[cursor..*m_start];
                        if !seg_before.is_empty() {
                            rebuilt.push_str(&build_run_with_rpr(
                                first_run.rpr_xml.as_deref(),
                                seg_before,
                                false,
                            ));
                        }
                        if !rebuilt.is_empty()
                            || first_run.run_span.start > ins.ins_span.start + ins.open_tag.len()
                        {
                            rebuilt.push_str("</w:ins>");
                        }
                        let del_inner = build_run_with_rpr(
                            first_run.rpr_xml.as_deref(),
                            &hay[*m_start..*m_end],
                            true,
                        );
                        rebuilt.push_str(&tb.as_mut().unwrap().wrap_deletion(&del_inner)?);
                        rebuilt.push_str(&compile_inline_xml(
                            new_text,
                            &tpl.run_style,
                            opts.mode,
                            tb.as_mut(),
                        )?);
                        rebuilt.push_str(&ins.open_tag);
                        cursor = *m_end;
                    }
                    let tail = &hay[cursor..];
                    if !tail.is_empty() {
                        rebuilt.push_str(&build_run_with_rpr(
                            last_run.rpr_xml.as_deref(),
                            tail,
                            false,
                        ));
                    } else if last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end {
                        // Trim dangling open tag if at exact end of <w:ins>.
                        let trim_pos = rebuilt.len() - ins.open_tag.len();
                        rebuilt.truncate(trim_pos);
                    }
                    let patch_start = if first_run.run_span.start == ins.ins_span.start + ins.open_tag.len() {
                        ins.ins_span.start
                    } else {
                        first_run.run_span.start
                    };
                    let patch_end = if last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end {
                        ins.ins_span.end
                    } else {
                        last_run.run_span.end
                    };
                    patches.replace(ByteSpan { start: patch_start, end: patch_end }, rebuilt);
                    count += match_ranges.len();
                    continue 'cluster_loop;
                }
            }

            for (m_start, m_end) in &match_ranges {
                let seg_before = &hay[cursor..*m_start];
                if !seg_before.is_empty() {
                    rebuilt.push_str(&build_run_with_rpr(
                        first_run.rpr_xml.as_deref(),
                        seg_before,
                        false,
                    ));
                }
                if let Some(tb_ref) = tb.as_mut() {
                    let del_inner = build_run_with_rpr(
                        first_run.rpr_xml.as_deref(),
                        &hay[*m_start..*m_end],
                        true,
                    );
                    rebuilt.push_str(&tb_ref.wrap_deletion(&del_inner)?);
                    rebuilt.push_str(&compile_inline_xml(
                        new_text,
                        &tpl.run_style,
                        opts.mode,
                        Some(tb_ref),
                    )?);
                } else {
                    rebuilt.push_str(&compile_inline_xml(
                        new_text,
                        &tpl.run_style,
                        opts.mode,
                        None,
                    )?);
                }
                cursor = *m_end;
            }
            let tail = &hay[cursor..];
            if !tail.is_empty() {
                rebuilt.push_str(&build_run_with_rpr(
                    last_run.rpr_xml.as_deref(),
                    tail,
                    false,
                ));
            }
            patches.replace(
                ByteSpan {
                    start: first_run.run_span.start,
                    end: last_run.run_span.end,
                },
                rebuilt,
            );
            count += match_ranges.len();
        }

        if !replace_all {
            break;
        }
    }

    if count == 0 {
        return Err(ReviewError::Edit(format!(
            "text '{old_text}' not found in any editable segment of p{} (note: fields/math are protected barriers)",
            para.index
        )));
    }

    let updated = patches.apply(doc_xml)?;
    Ok((
        updated,
        EditReport {
            action: "replace_text".to_string(),
            para_idx: para.index,
            replacements: count,
            track_changes: opts.track_changes,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_single_cluster_replacement(
    cluster: &EditableCluster,
    run_offsets: &[(usize, usize)],
    m_start: usize,
    m_end: usize,
    new_text: &str,
    default_style: &RunStyle,
    mode: RichMode,
    mut track: Option<&mut TrackChangeBuilder>,
) -> Result<(ByteSpan, String), ReviewError> {
    let first_idx = run_offsets
        .iter()
        .position(|(s, e)| *e > m_start && *s < m_end)
        .unwrap();
    let last_idx = run_offsets
        .iter()
        .rposition(|(s, e)| *e > m_start && *s < m_end)
        .unwrap();

    let first_run: &EditableRun = &cluster.runs[first_idx];
    let last_run: &EditableRun = &cluster.runs[last_idx];
    let prefix = &first_run.text[..(m_start - run_offsets[first_idx].0)];
    let suffix = &last_run.text[(m_end - run_offsets[last_idx].0)..];

    let prefix_xml = if prefix.is_empty() {
        String::new()
    } else {
        build_run_with_rpr(first_run.rpr_xml.as_deref(), prefix, false)
    };
    let suffix_xml = if suffix.is_empty() {
        String::new()
    } else {
        build_run_with_rpr(last_run.rpr_xml.as_deref(), suffix, false)
    };

    if let Some(tb) = track.as_deref_mut() {
        let mut del_runs = String::new();
        for idx in first_idx..=last_idx {
            let r = &cluster.runs[idx];
            let (rs, re) = run_offsets[idx];
            let slice_s = m_start.saturating_sub(rs);
            let slice_e = (m_end.min(re)) - rs;
            let del_slice = &r.text[slice_s..slice_e];
            if !del_slice.is_empty() {
                del_runs.push_str(&build_run_with_rpr(r.rpr_xml.as_deref(), del_slice, true));
            }
        }
        let del_xml = tb.wrap_deletion(&del_runs)?;
        let ins_xml = compile_inline_xml(new_text, default_style, mode, Some(tb))?;

        if let Some(ins) = &cluster.ins_wrapper {
            let at_ins_start =
                prefix.is_empty() && first_run.run_span.start == ins.ins_span.start + ins.open_tag.len();
            let at_ins_end =
                suffix.is_empty() && last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end;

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

            let mut out = String::new();
            if !at_ins_start {
                out.push_str(&prefix_xml);
                out.push_str("</w:ins>");
            }
            out.push_str(&del_xml);
            out.push_str(&ins_xml);
            if !at_ins_end {
                out.push_str(&ins.open_tag);
                out.push_str(&suffix_xml);
            }
            return Ok((
                ByteSpan {
                    start: patch_start,
                    end: patch_end,
                },
                out,
            ));
        }

        let mut out = String::new();
        out.push_str(&prefix_xml);
        out.push_str(&del_xml);
        out.push_str(&ins_xml);
        out.push_str(&suffix_xml);
        return Ok((
            ByteSpan {
                start: first_run.run_span.start,
                end: last_run.run_span.end,
            },
            out,
        ));
    }

    // Non-tracked replacement (still safe if inside an <w:ins> when no <m:oMath> is emitted;
    // if <m:oMath> is emitted inside <w:ins>, split <w:ins> cleanly!).
    let mid_xml = compile_inline_xml(new_text, default_style, mode, None)?;
    if let Some(ins) = &cluster.ins_wrapper {
        if mid_xml.contains("<m:oMath") {
            let at_ins_start = prefix.is_empty()
                && first_run.run_span.start == ins.ins_span.start + ins.open_tag.len();
            let at_ins_end =
                suffix.is_empty() && last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end;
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
            let mut out = String::new();
            if !at_ins_start {
                out.push_str(&prefix_xml);
                out.push_str("</w:ins>");
            }
            out.push_str(&mid_xml);
            if !at_ins_end {
                out.push_str(&ins.open_tag);
                out.push_str(&suffix_xml);
            }
            return Ok((
                ByteSpan {
                    start: patch_start,
                    end: patch_end,
                },
                out,
            ));
        }
    }

    Ok((
        ByteSpan {
            start: first_run.run_span.start,
            end: last_run.run_span.end,
        },
        format!("{prefix_xml}{mid_xml}{suffix_xml}"),
    ))
}

/// Inserts a new styled paragraph before or after the selected anchor paragraph.
pub fn edit_insert_paragraph(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    before: bool,
    text: &str,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let para = resolve_paragraph(index, selector)?;
    let tpl = extract_para_style_template(para.span.slice(doc_xml));
    let date_iso = opts.resolved_date();

    let mut tb = if opts.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.author,
            &date_iso,
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    let ppr_xml = if let Some(tb_ref) = tb.as_mut() {
        let p_rev_id = tb_ref.alloc_id();
        inject_ppr_revision_marker(&tpl.p_pr_xml, "ins", p_rev_id, &opts.author, &date_iso)
    } else {
        tpl.p_pr_xml
    };

    let body_xml = compile_inline_xml(text, &tpl.run_style, opts.mode, tb.as_mut())?;
    let new_para_xml = format!("<w:p>{ppr_xml}{body_xml}</w:p>");

    let offset = if before {
        para.span.start
    } else {
        para.span.end
    };
    let mut patches = PatchSet::new();
    patches.insert_at(offset, new_para_xml);
    let updated = patches.apply(doc_xml)?;

    Ok((
        updated,
        EditReport {
            action: if before {
                "insert_before".to_string()
            } else {
                "insert_after".to_string()
            },
            para_idx: para.index,
            replacements: 1,
            track_changes: opts.track_changes,
        },
    ))
}

/// Deletes a paragraph (or marks all its runs and paragraph break as `<w:del>` when tracked).
/// Refuses to delete paragraphs containing Zotero/EndNote citations unless `allow_citation_delete` is set.
pub fn edit_delete_paragraph(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    let para = resolve_paragraph(index, selector)?;

    if !opts.allow_citation_delete {
        let cites = detect_citations(doc_xml, index);
        if cites.iter().any(|c| c.para_idx == Some(para.index)) {
            return Err(ReviewError::Edit(format!(
                "refusing to delete p{} because it contains managed citation fields (pass --allow-citation-delete to override)",
                para.index
            )));
        }
    }

    let mut patches = PatchSet::new();
    if !opts.track_changes {
        patches.delete(para.span);
        let updated = patches.apply(doc_xml)?;
        return Ok((
            updated,
            EditReport {
                action: "delete_para".to_string(),
                para_idx: para.index,
                replacements: 1,
                track_changes: false,
            },
        ));
    }

    let date_iso = opts.resolved_date();
    let mut tb = TrackChangeBuilder::new(&opts.author, &date_iso, index.revision_stats.max_id);
    let tpl = extract_para_style_template(para.span.slice(doc_xml));
    let p_del_id = tb.alloc_id();
    let new_ppr = inject_ppr_revision_marker(&tpl.p_pr_xml, "del", p_del_id, &opts.author, &date_iso);

    if let Some(ppr_end) = para.p_pr_end {
        let p_open_end = para.span.start
            + para
                .span
                .slice(doc_xml)
                .find('>')
                .map(|i| i + 1)
                .unwrap_or(5);
        patches.replace(
            ByteSpan {
                start: p_open_end,
                end: ppr_end,
            },
            new_ppr,
        );
    } else {
        let p_open_end = para.span.start
            + para
                .span
                .slice(doc_xml)
                .find('>')
                .map(|i| i + 1)
                .unwrap_or(5);
        patches.insert_at(p_open_end, new_ppr);
    }

    // Remove math inside the deleted paragraph so no orphan <m:oMath> remains.
    for m in &index.math_spans {
        if m.para_idx == Some(para.index) && !m.wrapped_in_revision {
            patches.delete(m.span);
        }
    }

    let clusters = extract_editable_clusters(doc_xml, para.span)?;
    for cluster in &clusters {
        if let Some(ins) = &cluster.ins_wrapper {
            // Deleting newly inserted text removes the <w:ins> or marks it deleted.
            // Wrap outer replacement as deleted text and remove the wrapper cleanly.
            let mut del_runs = String::new();
            for r in &cluster.runs {
                del_runs.push_str(&build_run_with_rpr(r.rpr_xml.as_deref(), &r.text, true));
            }
            let del_xml = tb.wrap_deletion(&del_runs)?;
            let first = cluster.runs.first().unwrap();
            let last = cluster.runs.last().unwrap();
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
            let mut del_runs = String::new();
            for r in &cluster.runs {
                del_runs.push_str(&build_run_with_rpr(r.rpr_xml.as_deref(), &r.text, true));
            }
            let del_xml = tb.wrap_deletion(&del_runs)?;
            let first = cluster.runs.first().unwrap();
            let last = cluster.runs.last().unwrap();
            patches.replace(
                ByteSpan {
                    start: first.run_span.start,
                    end: last.run_span.end,
                },
                del_xml,
            );
        }
    }

    let updated = patches.apply(doc_xml)?;
    Ok((
        updated,
        EditReport {
            action: "delete_para".to_string(),
            para_idx: para.index,
            replacements: 1,
            track_changes: true,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_para_by_w14_para_id_and_bookmark_name() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
            r#"<w:p w14:paraId="AA11BB22"><w:r><w:t>First</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="CC33DD44"><w:bookmarkStart w:id="1" w:name="TargetSec"/><w:r><w:t>Second</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let sel_id = ParaSelector::from_args(Some("id:aa11bb22"), None).unwrap();
        assert_eq!(resolve_paragraph(&idx, &sel_id).unwrap().index, 0);
        let sel_bm = ParaSelector::from_args(Some("bm:TargetSec"), None).unwrap();
        assert_eq!(resolve_paragraph(&idx, &sel_bm).unwrap().index, 1);
    }
}
