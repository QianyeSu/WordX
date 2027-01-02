use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::style::{extract_cloned_para_style_template, strip_ppr_ins_del};
use wordx_span::{
    ByteSpan, DocumentIndex, OMML_NS_URI, PatchSet, TextboxParagraphSpan, TextboxSpan,
    ensure_part_xmlns, extract_editable_clusters_with_context, extract_para_style_template,
    inject_ppr_revision_marker, scan_container_incoming_complex_fields,
};

use crate::edit::{EditOptions, replace_in_para_span};
use crate::rich::{RichMode, compile_inline_xml};
use crate::{ReviewError, TrackChangeBuilder};

/// Selects a target textbox by 0-based index, `textbox_id`, shape `name`, or unique text anchor.
#[derive(Debug, Clone)]
pub enum TextboxSelector {
    Index(usize),
    Id(String),
    Name(String),
    Anchor(String),
}

impl TextboxSelector {
    pub fn from_args(
        idx: Option<usize>,
        id: Option<&str>,
        name: Option<&str>,
        anchor: Option<&str>,
    ) -> Result<Self, ReviewError> {
        let mut chosen: Option<Self> = None;
        let mut count = 0usize;

        if let Some(i) = idx {
            chosen = Some(Self::Index(i));
            count += 1;
        }
        if let Some(v) = id.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Id(v.to_string()));
            count += 1;
        }
        if let Some(v) = name.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Name(v.to_string()));
            count += 1;
        }
        if let Some(v) = anchor.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Anchor(v.to_string()));
            count += 1;
        }

        match (count, chosen) {
            (1, Some(sel)) => Ok(sel),
            (0, _) => Err(ReviewError::Edit(
                "must specify one textbox selector: --idx, --id, --name, or --anchor".into(),
            )),
            _ => Err(ReviewError::Edit(
                "specify only one textbox selector (--idx, --id, --name, or --anchor)".into(),
            )),
        }
    }
}

/// Summary metadata for a textbox returned by [`list_textboxes`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextboxInfo {
    pub idx: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub has_choice: bool,
    pub has_fallback: bool,
    pub choice_fallback_in_sync: bool,
    pub para_count: usize,
    #[serde(default)]
    pub host_para_idx: Option<usize>,
    pub text_preview: String,
}

/// Full inspected details of a textbox returned by [`read_textbox`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextboxDetail {
    pub idx: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub has_choice: bool,
    pub has_fallback: bool,
    pub choice_fallback_in_sync: bool,
    #[serde(default)]
    pub host_para_idx: Option<usize>,
    pub paragraphs: Vec<TextboxParagraphSpan>,
    pub text: String,
    #[serde(default)]
    pub fallback_text: Option<String>,
}

/// Summary returned after updating a textbox via [`replace_textbox_text`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextboxReplaceReport {
    pub idx: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub previous_text: String,
    pub new_text: String,
    pub replacements: usize,
    pub choice_updated: bool,
    pub fallback_updated: bool,
    pub track_changes: bool,
}

fn make_preview(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut iter = single.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn is_choice_fallback_in_sync(tb: &TextboxSpan) -> bool {
    if tb.choice_content_span.is_some() && tb.fallback_content_span.is_some() {
        tb.fallback_text.as_deref() == Some(tb.text.as_str())
    } else {
        true
    }
}

/// Resolves a [`TextboxSelector`] against `DocumentIndex::textboxes`.
pub fn resolve_textbox<'a>(
    index: &'a DocumentIndex,
    selector: &TextboxSelector,
) -> Result<&'a TextboxSpan, ReviewError> {
    match selector {
        TextboxSelector::Index(i) => index.textboxes.get(*i).ok_or_else(|| {
            ReviewError::Edit(format!(
                "textbox index {i} out of range (0..{})",
                index.textboxes.len()
            ))
        }),
        TextboxSelector::Id(id) => index
            .textboxes
            .iter()
            .find(|tb| tb.textbox_id.as_deref() == Some(id.as_str()))
            .ok_or_else(|| ReviewError::Edit(format!("no textbox found with id '{id}'"))),
        TextboxSelector::Name(name) => index
            .textboxes
            .iter()
            .find(|tb| tb.name.as_deref() == Some(name.as_str()))
            .ok_or_else(|| ReviewError::Edit(format!("no textbox found with name '{name}'"))),
        TextboxSelector::Anchor(needle) => {
            let matches: Vec<&TextboxSpan> = index
                .textboxes
                .iter()
                .filter(|tb| tb.text.contains(needle.as_str()))
                .collect();
            match matches.len() {
                0 => Err(ReviewError::Edit(format!(
                    "anchor '{needle}' matched 0 textboxes"
                ))),
                1 => Ok(matches[0]),
                n => {
                    let ids: Vec<String> = matches
                        .iter()
                        .take(6)
                        .map(|tb| tb.index.to_string())
                        .collect();
                    Err(ReviewError::Edit(format!(
                        "anchor '{needle}' matched {n} textboxes ({}); narrow the anchor or use --idx",
                        ids.join(", ")
                    )))
                }
            }
        }
    }
}

/// Lists all indexed textboxes in document order.
pub fn list_textboxes(index: &DocumentIndex) -> Vec<TextboxInfo> {
    index
        .textboxes
        .iter()
        .map(|tb| TextboxInfo {
            idx: tb.index,
            id: tb.textbox_id.clone(),
            name: tb.name.clone(),
            has_choice: tb.choice_content_span.is_some(),
            has_fallback: tb.fallback_content_span.is_some(),
            choice_fallback_in_sync: is_choice_fallback_in_sync(tb),
            para_count: tb.paragraphs.len(),
            host_para_idx: tb.host_para_idx,
            text_preview: make_preview(&tb.text, 120),
        })
        .collect()
}

/// Reads the full paragraphs and text of a single selected textbox.
pub fn read_textbox(
    index: &DocumentIndex,
    selector: &TextboxSelector,
) -> Result<TextboxDetail, ReviewError> {
    let tb = resolve_textbox(index, selector)?;
    Ok(TextboxDetail {
        idx: tb.index,
        id: tb.textbox_id.clone(),
        name: tb.name.clone(),
        has_choice: tb.choice_content_span.is_some(),
        has_fallback: tb.fallback_content_span.is_some(),
        choice_fallback_in_sync: is_choice_fallback_in_sync(tb),
        host_para_idx: tb.host_para_idx,
        paragraphs: tb.paragraphs.clone(),
        text: tb.text.clone(),
        fallback_text: tb.fallback_text.clone(),
    })
}

/// Replaces text inside the selected textbox, synchronizing BOTH `<mc:Choice><wps:txbx>`
/// and `<mc:Fallback><v:textbox>` (when paired inside `<mc:AlternateContent>`) in exact
/// ECMA-376 order via `wordx_span::PatchSet`, with optional `--track` revision markup.
///
/// - When `old_text` is `Some(old)`: performs surgical run-level replacement across
///   the textbox's editable paragraphs (`replace_all` controls first vs all occurrences).
/// - When `old_text` is `None`: replaces all paragraphs inside `<w:txbxContent>` with
///   `new_text` (split on `\n`), refusing to overwrite textboxes containing `<m:oMath>`
///   or `<w:fldChar>` fields.
pub fn replace_textbox_text(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &TextboxSelector,
    old_text: Option<&str>,
    new_text: &str,
    replace_all: bool,
    opts: &EditOptions,
) -> Result<(String, TextboxReplaceReport), ReviewError> {
    let tb = resolve_textbox(index, selector)?;
    let previous_text = tb.text.clone();

    let mut rev_builder = if opts.track_changes {
        Some(TrackChangeBuilder::new(
            &opts.author,
            opts.resolved_date(),
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    let (mut updated, replacements, choice_updated, fallback_updated) = match old_text {
        Some(old) => {
            if old.is_empty() {
                return Err(ReviewError::Edit("old_text cannot be empty".to_string()));
            }
            replace_textbox_substring(
                doc_xml,
                index,
                tb,
                old,
                new_text,
                replace_all,
                opts.mode,
                opts.word_diff,
                rev_builder.as_mut(),
            )?
        }
        None => replace_textbox_whole(doc_xml, tb, new_text, opts.mode, rev_builder.as_mut())?,
    };

    if updated.contains("<m:") {
        updated = ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI)?;
    }

    let updated_idx = DocumentIndex::parse(&updated)?;
    let post_text = updated_idx
        .textboxes
        .get(tb.index)
        .map(|t| t.text.clone())
        .unwrap_or_else(|| new_text.to_string());

    Ok((
        updated,
        TextboxReplaceReport {
            idx: tb.index,
            id: tb.textbox_id.clone(),
            name: tb.name.clone(),
            previous_text,
            new_text: post_text,
            replacements,
            choice_updated,
            fallback_updated,
            track_changes: opts.track_changes,
        },
    ))
}

fn has_protected_txbx_structure(raw: &str) -> bool {
    let mut reader = Reader::from_str(raw);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return false,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if matches!(
                    e.name().as_ref(),
                    "m:oMath"
                        | "m:oMathPara"
                        | "w:fldChar"
                        | "w:fldSimple"
                        | "w:instrText"
                        | "w:tbl"
                ) {
                    return true;
                }
            }
            _ => {}
        }
    }
}

#[inline]
fn lookup_incoming_cf(table: &[(usize, Vec<bool>)], para_start: usize) -> &[bool] {
    if table.is_empty() {
        return &[];
    }
    match table.binary_search_by_key(&para_start, |&(start, _)| start) {
        Ok(idx) => table.get(idx).map_or(&[], |(_, stack)| stack.as_slice()),
        Err(_) => &[],
    }
}

#[allow(clippy::too_many_arguments)]
fn replace_textbox_substring(
    doc_xml: &str,
    index: &DocumentIndex,
    tb: &TextboxSpan,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    mode: RichMode,
    word_diff: bool,
    mut rev_builder: Option<&mut TrackChangeBuilder>,
) -> Result<(String, usize, bool, bool), ReviewError> {
    let mut patches = PatchSet::new();
    let mut choice_count = 0usize;
    let mut fb_count = 0usize;

    if tb.choice_content_span.is_some() {
        for p in &tb.paragraphs {
            let c = replace_in_para_span(
                doc_xml,
                p.span,
                index.incoming_complex_fields(p.span.start),
                old_text,
                new_text,
                replace_all,
                true,
                mode,
                word_diff,
                rev_builder.as_deref_mut(),
                &mut patches,
            )?;
            choice_count += c;
            if c > 0 && !replace_all {
                break;
            }
        }
        if choice_count == 0 {
            return Err(ReviewError::Edit(format!(
                "text '{old_text}' not found in any editable segment of textbox #{} (note: fields/math are protected barriers)",
                tb.index
            )));
        }

        if let Some(fb_content_span) = tb.fallback_content_span {
            let fb_cf = scan_container_incoming_complex_fields(doc_xml, fb_content_span)?;
            for fb_span in &tb.fallback_para_spans {
                let c = replace_in_para_span(
                    doc_xml,
                    *fb_span,
                    lookup_incoming_cf(&fb_cf, fb_span.start),
                    old_text,
                    new_text,
                    replace_all,
                    true,
                    mode,
                    word_diff,
                    rev_builder.as_deref_mut(),
                    &mut patches,
                )?;
                fb_count += c;
                if c > 0 && !replace_all {
                    break;
                }
            }
        }

        let updated = patches.apply(doc_xml)?;
        if tb.fallback_content_span.is_some() && fb_count == 0 {
            // Choice and Fallback were previously out of sync (or Fallback had no matching run):
            // re-index the Choice-updated XML and mirror Choice's post-edit text into Fallback,
            // unless Fallback contains protected equations, fields, or tables.
            let mid_idx = DocumentIndex::parse(&updated)?;
            if let Some(mid_tb) = mid_idx.textboxes.get(tb.index)
                && let Some(mid_fb_span) = mid_tb.fallback_content_span
            {
                if has_protected_txbx_structure(mid_fb_span.slice(&updated)) {
                    return Ok((updated, choice_count, true, false));
                }
                let mut sync_patches = PatchSet::new();
                let lines: Vec<&str> = mid_tb
                    .text
                    .split('\n')
                    .map(|line| line.trim_end_matches('\r'))
                    .collect();
                patch_txbx_content_full(
                    &updated,
                    mid_fb_span,
                    &mid_tb.fallback_para_spans,
                    &lines,
                    RichMode::Plain,
                    rev_builder,
                    &mut sync_patches,
                )?;
                let synced = sync_patches.apply(&updated)?;
                return Ok((synced, choice_count, true, true));
            }
            return Ok((updated, choice_count, true, false));
        }

        return Ok((updated, choice_count, true, fb_count > 0));
    }

    // Standalone Legacy VML <v:textbox> or Fallback-only textbox.
    let fb_cf = match tb.fallback_content_span {
        Some(fb_content_span) => scan_container_incoming_complex_fields(doc_xml, fb_content_span)?,
        None => Vec::new(),
    };
    for fb_span in &tb.fallback_para_spans {
        let c = replace_in_para_span(
            doc_xml,
            *fb_span,
            lookup_incoming_cf(&fb_cf, fb_span.start),
            old_text,
            new_text,
            replace_all,
            true,
            mode,
            word_diff,
            rev_builder.as_deref_mut(),
            &mut patches,
        )?;
        fb_count += c;
        if c > 0 && !replace_all {
            break;
        }
    }
    if fb_count == 0 {
        return Err(ReviewError::Edit(format!(
            "text '{old_text}' not found in any editable segment of textbox #{} (note: fields/math are protected barriers)",
            tb.index
        )));
    }

    let updated = patches.apply(doc_xml)?;
    Ok((updated, fb_count, false, true))
}

fn replace_textbox_whole(
    doc_xml: &str,
    tb: &TextboxSpan,
    new_text: &str,
    mode: RichMode,
    mut rev_builder: Option<&mut TrackChangeBuilder>,
) -> Result<(String, usize, bool, bool), ReviewError> {
    for check_span in [tb.choice_content_span, tb.fallback_content_span]
        .into_iter()
        .flatten()
    {
        if has_protected_txbx_structure(check_span.slice(doc_xml)) {
            return Err(ReviewError::Edit(format!(
                "refusing to overwrite textbox #{} containing equations or citation fields or tables; use --old surgical replacement instead",
                tb.index
            )));
        }
    }

    let lines: Vec<&str> = new_text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let mut patches = PatchSet::new();
    let mut choice_updated = false;
    let mut fallback_updated = false;

    if let Some(choice_span) = tb.choice_content_span {
        let choice_para_spans: Vec<ByteSpan> = tb.paragraphs.iter().map(|p| p.span).collect();
        patch_txbx_content_full(
            doc_xml,
            choice_span,
            &choice_para_spans,
            &lines,
            mode,
            rev_builder.as_deref_mut(),
            &mut patches,
        )?;
        choice_updated = true;
    }

    if let Some(fb_span) = tb.fallback_content_span {
        patch_txbx_content_full(
            doc_xml,
            fb_span,
            &tb.fallback_para_spans,
            &lines,
            mode,
            rev_builder,
            &mut patches,
        )?;
        fallback_updated = true;
    }

    if !choice_updated && !fallback_updated {
        return Err(ReviewError::Edit(format!(
            "textbox #{} has no <w:txbxContent> container",
            tb.index
        )));
    }

    let updated = patches.apply(doc_xml)?;
    Ok((updated, 1, choice_updated, fallback_updated))
}

fn patch_txbx_content_full(
    doc_xml: &str,
    content_span: ByteSpan,
    para_spans: &[ByteSpan],
    lines: &[&str],
    mode: RichMode,
    mut rev_builder: Option<&mut TrackChangeBuilder>,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    let cloned_tpl = para_spans
        .first()
        .map(|s| extract_cloned_para_style_template(s.slice(doc_xml)))
        .unwrap_or_default();

    let mut rebuilt = String::new();
    if let Some(tb_ref) = rev_builder.as_deref_mut() {
        let total_paras = para_spans.len().max(lines.len());
        for idx in 0..total_paras {
            if idx < para_spans.len() {
                let p_span = para_spans[idx];
                let para_tpl = extract_para_style_template(p_span.slice(doc_xml));
                let base_ppr = strip_ppr_ins_del(&para_tpl.p_pr_xml);
                let mark_break_del = para_spans.len() > lines.len()
                    && idx >= lines.len().saturating_sub(1)
                    && idx + 1 < para_spans.len();
                let p_pr = if mark_break_del {
                    let del_id = tb_ref.alloc_id();
                    inject_ppr_revision_marker(
                        &base_ppr,
                        "del",
                        del_id,
                        &tb_ref.author,
                        &tb_ref.date_iso,
                    )
                } else {
                    base_ppr
                };

                let mut del_runs = String::new();
                let clusters = extract_editable_clusters_with_context(doc_xml, p_span, true, &[])?;
                for cluster in &clusters {
                    for r in &cluster.runs {
                        if !r.text.is_empty() {
                            del_runs.push_str(&crate::track::build_run_with_rpr_xml(
                                r.rpr_xml.as_deref(),
                                &r.text,
                                true,
                            ));
                        }
                    }
                }

                let mut inner = String::new();
                if !del_runs.is_empty() {
                    inner.push_str(&tb_ref.wrap_deletion(&del_runs)?);
                }
                if let Some(line) = lines.get(idx)
                    && !line.is_empty()
                {
                    inner.push_str(&compile_inline_xml(
                        line,
                        &para_tpl.run_style,
                        mode,
                        Some(tb_ref),
                    )?);
                }
                rebuilt.push_str(&format!("<w:p>{p_pr}{inner}</w:p>"));
            } else {
                let p_pr = if idx > 0 {
                    let marker_id = tb_ref.alloc_id();
                    inject_ppr_revision_marker(
                        &cloned_tpl.p_pr_xml,
                        "ins",
                        marker_id,
                        &tb_ref.author,
                        &tb_ref.date_iso,
                    )
                } else {
                    cloned_tpl.p_pr_xml.clone()
                };
                let mut inner = String::new();
                let line = lines[idx];
                if !line.is_empty() {
                    inner.push_str(&compile_inline_xml(
                        line,
                        &cloned_tpl.run_style,
                        mode,
                        Some(tb_ref),
                    )?);
                }
                rebuilt.push_str(&format!("<w:p>{p_pr}{inner}</w:p>"));
            }
        }
    } else {
        for line in lines {
            let inner = if line.is_empty() {
                String::new()
            } else {
                compile_inline_xml(line, &cloned_tpl.run_style, mode, None)?
            };
            rebuilt.push_str(&format!("<w:p>{}{inner}</w:p>", cloned_tpl.p_pr_xml));
        }
    }

    let raw = content_span.slice(doc_xml);
    if raw.ends_with("/>") {
        let prefix = raw
            .strip_suffix("/>")
            .map(str::trim_end)
            .unwrap_or("<w:txbxContent");
        patches.replace(content_span, format!("{prefix}>{rebuilt}</w:txbxContent>"));
    } else {
        let open_end_rel = raw
            .find('>')
            .ok_or_else(|| ReviewError::Xml("malformed <w:txbxContent> start tag".into()))?
            + 1;
        let close_start_rel = raw
            .rfind("</w:txbxContent>")
            .ok_or_else(|| ReviewError::Xml("malformed <w:txbxContent> closing tag".into()))?;
        patches.replace(
            ByteSpan {
                start: content_span.start + open_end_rel,
                end: content_span.start + close_start_rel,
            },
            rebuilt,
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAIRED_DOC: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml">"#,
        r#"<w:body>"#,
        r#"<w:p><w:r><w:t>Body text</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><mc:AlternateContent>"#,
        r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="2" name="Callout 1"/><wps:wsp><wps:cNvPr id="0" name=""/><wps:txbx><w:txbxContent><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Draft caption v1</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
        r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1026" alt="Callout 1"><v:textbox><w:txbxContent><w:p><w:r><w:t>Draft caption v1</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
        r#"</mc:AlternateContent></w:r></w:p>"#,
        r#"</w:body></w:document>"#
    );

    #[test]
    fn list_read_and_surgical_replace_syncs_choice_and_fallback_with_track_changes() {
        let idx = DocumentIndex::parse(PAIRED_DOC).unwrap();
        let list = list_textboxes(&idx);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id.as_deref(), Some("2"));
        assert_eq!(list[0].name.as_deref(), Some("Callout 1"));
        assert!(list[0].has_choice);
        assert!(list[0].has_fallback);
        assert!(list[0].choice_fallback_in_sync);

        let detail = read_textbox(&idx, &TextboxSelector::Name("Callout 1".into())).unwrap();
        assert_eq!(detail.text, "Draft caption v1");

        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = replace_textbox_text(
            PAIRED_DOC,
            &idx,
            &TextboxSelector::Index(0),
            Some("Draft"),
            "Final",
            false,
            &opts,
        )
        .unwrap();

        assert!(rep.choice_updated);
        assert!(rep.fallback_updated);
        assert_eq!(rep.previous_text, "Draft caption v1");
        assert_eq!(rep.new_text, "Final caption v1");

        let idx_after = DocumentIndex::parse(&updated).unwrap();
        let detail_after = read_textbox(&idx_after, &TextboxSelector::Index(0)).unwrap();
        assert_eq!(detail_after.text, "Final caption v1");
        assert_eq!(
            detail_after.fallback_text.as_deref(),
            Some("Final caption v1")
        );
        assert!(detail_after.choice_fallback_in_sync);

        // Preserve exact root tag & Choice-before-Fallback ECMA-376 order.
        assert_eq!(
            idx_after.root_open_tag_span.slice(&updated),
            idx.root_open_tag_span.slice(PAIRED_DOC)
        );
        let choice_pos = updated.find("<mc:Choice").unwrap();
        let fallback_pos = updated.find("<mc:Fallback").unwrap();
        assert!(choice_pos < fallback_pos);
        assert!(updated[fallback_pos..].contains("<w:delText>Draft</w:delText>"));
        assert!(updated[fallback_pos..].contains("<w:t>Final</w:t>"));
        assert!(updated[choice_pos..fallback_pos].contains("<w:b/>"));
    }

    #[test]
    fn whole_textbox_replace_syncs_drifted_fallback_and_guards_math() {
        let drifted = PAIRED_DOC.replacen(
            "<v:textbox><w:txbxContent><w:p><w:r><w:t>Draft caption v1</w:t></w:r></w:p>",
            "<v:textbox><w:txbxContent><w:p><w:r><w:t>Stale fallback</w:t></w:r></w:p>",
            1,
        );
        let idx = DocumentIndex::parse(&drifted).unwrap();
        assert!(!list_textboxes(&idx)[0].choice_fallback_in_sync);

        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = replace_textbox_text(
            &drifted,
            &idx,
            &TextboxSelector::Anchor("Draft caption".into()),
            Some("v1"),
            "v2",
            false,
            &opts,
        )
        .unwrap();
        assert!(rep.choice_updated && rep.fallback_updated);
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert!(list_textboxes(&idx2)[0].choice_fallback_in_sync);
        assert_eq!(idx2.textboxes[0].text, "Draft caption v2");
        assert_eq!(
            idx2.textboxes[0].fallback_text.as_deref(),
            Some("Draft caption v2")
        );

        // Whole-textbox multiline replacement preserves <w:pPr> & updates both branches.
        let (updated_multi, rep_multi) = replace_textbox_text(
            &updated,
            &idx2,
            &TextboxSelector::Index(0),
            None,
            "Line One\nLine Two",
            false,
            &opts,
        )
        .unwrap();
        assert!(rep_multi.choice_updated && rep_multi.fallback_updated);
        let idx3 = DocumentIndex::parse(&updated_multi).unwrap();
        assert_eq!(idx3.textboxes[0].paragraphs.len(), 2);
        assert_eq!(idx3.textboxes[0].text, "Line One\nLine Two");
        assert_eq!(
            idx3.textboxes[0].fallback_text.as_deref(),
            Some("Line One\nLine Two")
        );
        assert!(updated_multi.contains(r#"<w:pPr><w:jc w:val="center"/></w:pPr>"#));

        // Guard against overwriting math/citations without --old.
        let math_box = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:v="urn:schemas-microsoft-com:vml"><w:body><w:p><w:r><w:pict><v:shape id="m1"><v:textbox><w:txbxContent>"#,
            r#"<w:p><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p></w:body></w:document>"#,
        );
        let idx_m = DocumentIndex::parse(math_box).unwrap();
        let err = replace_textbox_text(
            math_box,
            &idx_m,
            &TextboxSelector::Index(0),
            None,
            "Plain",
            false,
            &opts,
        )
        .unwrap_err();
        assert!(err.to_string().contains("equations or citation fields"));
    }

    #[test]
    fn crlf_textbox_replacement_strips_carriage_returns_from_wt() {
        let idx = DocumentIndex::parse(PAIRED_DOC).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, _) = replace_textbox_text(
            PAIRED_DOC,
            &idx,
            &TextboxSelector::Index(0),
            None,
            "Alpha\r\nBeta\r",
            false,
            &opts,
        )
        .unwrap();
        assert!(!updated.contains('\r'));
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.textboxes[0].paragraphs.len(), 2);
        assert_eq!(idx2.textboxes[0].text, "Alpha\nBeta");
        assert_eq!(
            idx2.textboxes[0].fallback_text.as_deref(),
            Some("Alpha\nBeta")
        );
    }

    #[test]
    fn textbox_math_markup_auto_declares_xmlns_m_for_substring_and_whole_replace() {
        let idx = DocumentIndex::parse(PAIRED_DOC).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        let (sub_out, _) = replace_textbox_text(
            PAIRED_DOC,
            &idx,
            &TextboxSelector::Index(0),
            Some("v1"),
            "with $x^2$",
            false,
            &opts,
        )
        .unwrap();
        assert!(sub_out.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)));
        assert!(sub_out.contains("<m:oMath>"));
        wordx_span::verify_well_formed_part_xml(&sub_out).unwrap();

        let (whole_out, _) = replace_textbox_text(
            PAIRED_DOC,
            &idx,
            &TextboxSelector::Index(0),
            None,
            "Formula $x^2$",
            false,
            &opts,
        )
        .unwrap();
        assert!(whole_out.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)));
        assert!(whole_out.contains("<m:oMath>"));
        wordx_span::verify_well_formed_part_xml(&whole_out).unwrap();
    }

    fn build_prefixed_textbox_and_trailing_para_doc(
        prefix_target_bytes: usize,
        textbox_para_count: usize,
    ) -> String {
        let mut xml = String::with_capacity(prefix_target_bytes + 16_384);
        xml.push_str(concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Intro </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        ));

        let filler = "<w:p><w:r><w:t>Representative academic prose paragraph filler used to grow the document prefix before the trailing textbox and split target paragraph.</w:t></w:r></w:p>";
        let filler_count = prefix_target_bytes / filler.len();
        for _ in 0..filler_count {
            xml.push_str(filler);
        }

        let mut txbx_paras = String::new();
        for i in 0..textbox_para_count {
            txbx_paras.push_str(&format!(
                r#"<w:p><w:r><w:t>Callout line {i} token_old value</w:t></w:r></w:p>"#
            ));
        }

        xml.push_str(r#"<w:p><w:r><mc:AlternateContent>"#);
        xml.push_str(r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="2" name="BenchBox"/><wps:wsp><wps:cNvPr id="0" name=""/><wps:txbx><w:txbxContent>"#);
        xml.push_str(&txbx_paras);
        xml.push_str(
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
        );
        xml.push_str(r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1026" alt="BenchBox"><v:textbox><w:txbxContent>"#);
        xml.push_str(&txbx_paras);
        xml.push_str(r#"</w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#);
        xml.push_str(r#"</mc:AlternateContent></w:r></w:p>"#);
        xml.push_str(
            r#"<w:p><w:r><w:t>Trailing body sentence before anchor. Trailing body sentence after anchor.</w:t></w:r></w:p>"#,
        );
        xml.push_str(r#"</w:body></w:document>"#);
        xml
    }

    #[test]
    #[ignore = "manual release benchmark for textbox edit and anchored split prefix scaling"]
    fn bench_textbox_and_split_prefix_scaling() {
        use crate::edit::ParaSelector;
        use crate::edit_split::{SplitParaOptions, edit_split_paragraph};

        let median_ms = |mut samples: Vec<std::time::Duration>| -> f64 {
            samples.sort();
            let mid = samples.len() / 2;
            if samples.len().is_multiple_of(2) {
                (samples[mid - 1].as_secs_f64() + samples[mid].as_secs_f64()) * 500.0
            } else {
                samples[mid].as_secs_f64() * 1000.0
            }
        };

        for (label, prefix_bytes) in [("1MB", 1_000_000usize), ("10MB", 10_000_000usize)] {
            let doc = build_prefixed_textbox_and_trailing_para_doc(prefix_bytes, 20);
            let idx = DocumentIndex::parse(&doc).unwrap();
            let last_para_idx = idx.paragraphs.len() - 1;

            let sub_opts = EditOptions {
                track_changes: false,
                author: "Bench".to_string(),
                date_iso: Some("2026-01-01T00:00:00Z".to_string()),
                mode: RichMode::Plain,
                allow_citation_delete: false,
                word_diff: true,
                preserve_heading_props: false,
            };
            let tracked_opts = EditOptions {
                track_changes: true,
                ..sub_opts.clone()
            };
            let split_opts = SplitParaOptions {
                anchor: Some("before anchor.".to_string()),
                track_changes: false,
                ..Default::default()
            };
            let whole_replacement = (0..20)
                .map(|i| format!("Updated line {i}"))
                .collect::<Vec<_>>()
                .join("\n");

            let mut sub_times = Vec::with_capacity(10);
            let mut whole_times = Vec::with_capacity(10);
            let mut split_times = Vec::with_capacity(10);

            for _ in 0..10 {
                let t0 = std::time::Instant::now();
                let (_, rep) = replace_textbox_text(
                    &doc,
                    &idx,
                    &TextboxSelector::Index(0),
                    Some("token_old"),
                    "token_new",
                    true,
                    &sub_opts,
                )
                .unwrap();
                sub_times.push(t0.elapsed());
                assert_eq!(rep.replacements, 20);

                let t1 = std::time::Instant::now();
                let (_, rep_w) = replace_textbox_text(
                    &doc,
                    &idx,
                    &TextboxSelector::Index(0),
                    None,
                    &whole_replacement,
                    false,
                    &tracked_opts,
                )
                .unwrap();
                whole_times.push(t1.elapsed());
                assert!(rep_w.choice_updated && rep_w.fallback_updated);

                let t2 = std::time::Instant::now();
                let (_, rep_s) = edit_split_paragraph(
                    &doc,
                    &idx,
                    &ParaSelector::Index(last_para_idx),
                    &split_opts,
                )
                .unwrap();
                split_times.push(t2.elapsed());
                assert!(rep_s.first_para_text.ends_with("before anchor."));
            }

            println!(
                "[{label} prefix, doc={} bytes] median over 10 iters: textbox_substring={:.2}ms, textbox_tracked_whole={:.2}ms, anchored_split={:.3}ms",
                doc.len(),
                median_ms(sub_times),
                median_ms(whole_times),
                median_ms(split_times),
            );
        }
    }

    #[test]
    fn choice_and_fallback_substring_and_tracked_whole_replace_with_earlier_body_field() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Page </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><mc:AlternateContent>"#,
            r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="2" name="BoxWithBodyField"/><wps:wsp><wps:cNvPr id="0" name=""/><wps:txbx><w:txbxContent><w:p><w:r><w:t>Alpha token</w:t></w:r></w:p><w:p><w:r><w:t>Beta token</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
            r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1026" alt="BoxWithBodyField"><v:textbox><w:txbxContent><w:p><w:r><w:t>Alpha token</w:t></w:r></w:p><w:p><w:r><w:t>Beta token</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
            r#"</mc:AlternateContent></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: Some("2026-01-01T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        let (sub_out, sub_rep) = replace_textbox_text(
            doc,
            &idx,
            &TextboxSelector::Index(0),
            Some("token"),
            "updated",
            true,
            &opts,
        )
        .unwrap();
        assert_eq!(sub_rep.replacements, 2);
        assert!(sub_rep.choice_updated && sub_rep.fallback_updated);
        let sub_idx = DocumentIndex::parse(&sub_out).unwrap();
        assert_eq!(sub_idx.textboxes[0].text, "Alpha updated\nBeta updated");
        assert_eq!(
            sub_idx.textboxes[0].fallback_text.as_deref(),
            Some("Alpha updated\nBeta updated")
        );
        wordx_span::verify_well_formed_part_xml(&sub_out).unwrap();

        let tracked_opts = EditOptions {
            track_changes: true,
            ..opts
        };
        let (whole_out, whole_rep) = replace_textbox_text(
            doc,
            &idx,
            &TextboxSelector::Index(0),
            None,
            "Line One\nLine Two",
            false,
            &tracked_opts,
        )
        .unwrap();
        assert!(whole_rep.choice_updated && whole_rep.fallback_updated);
        assert!(whole_out.contains("<w:del "));
        assert!(whole_out.contains("<w:ins "));
        let whole_idx = DocumentIndex::parse(&whole_out).unwrap();
        assert_eq!(whole_idx.textboxes[0].text, "Line One\nLine Two");
        assert_eq!(
            whole_idx.textboxes[0].fallback_text.as_deref(),
            Some("Line One\nLine Two")
        );
        wordx_span::verify_well_formed_part_xml(&whole_out).unwrap();
    }

    #[test]
    fn fallback_textbox_multiparagraph_complex_field_protects_field_result_and_edits_trailing_text()
    {
        let txbx_inner = concat!(
            r#"<w:p><w:r><w:t>Start </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF Target </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>PROTECTED_TARGET</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> EDITABLE_TARGET</w:t></w:r></w:p>"#,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
                r#"<w:p><w:r><mc:AlternateContent>"#,
                r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="2" name="FieldBox"/><wps:wsp><wps:cNvPr id="0" name=""/><wps:txbx><w:txbxContent>{inner}</w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
                r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1026" alt="FieldBox"><v:textbox><w:txbxContent>{inner}</w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
                r#"</mc:AlternateContent></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            inner = txbx_inner,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };

        // Attempting to replace text inside the multi-paragraph complex field result must fail.
        let err = replace_textbox_text(
            &doc,
            &idx,
            &TextboxSelector::Index(0),
            Some("PROTECTED_TARGET"),
            "MUTATED",
            false,
            &opts,
        )
        .unwrap_err();
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("protected") || err_msg.contains("not found in any editable segment"),
            "unexpected error: {err_msg}"
        );

        // Replacing editable text after <w:fldChar w:fldCharType="end"/> updates both Choice and Fallback
        // while keeping the protected field result untouched in both branches.
        let (updated, rep) = replace_textbox_text(
            &doc,
            &idx,
            &TextboxSelector::Index(0),
            Some("EDITABLE_TARGET"),
            "DONE",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(rep.choice_updated && rep.fallback_updated);
        assert_eq!(updated.matches("PROTECTED_TARGET").count(), 2);
        assert_eq!(updated.matches("DONE").count(), 2);
        assert!(!updated.contains("EDITABLE_TARGET"));
        wordx_span::verify_well_formed_part_xml(&updated).unwrap();

        // Also test a Fallback-only <mc:Fallback><v:textbox> directly so container-bounded
        // scanning rejects edits inside the multi-paragraph field result and edits trailing text.
        let fb_only_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
                r#"<w:p><w:r><mc:AlternateContent>"#,
                r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1027" alt="FallbackOnlyFieldBox"><v:textbox><w:txbxContent>{inner}</w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
                r#"</mc:AlternateContent></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            inner = txbx_inner,
        );
        let fb_idx = DocumentIndex::parse(&fb_only_doc).unwrap();
        let fb_err = replace_textbox_text(
            &fb_only_doc,
            &fb_idx,
            &TextboxSelector::Index(0),
            Some("PROTECTED_TARGET"),
            "MUTATED",
            false,
            &opts,
        )
        .unwrap_err();
        let fb_err_msg = fb_err.to_string();
        assert!(
            fb_err_msg.contains("protected")
                || fb_err_msg.contains("not found in any editable segment"),
            "unexpected fallback-only error: {fb_err_msg}"
        );

        let (fb_updated, fb_rep) = replace_textbox_text(
            &fb_only_doc,
            &fb_idx,
            &TextboxSelector::Index(0),
            Some("EDITABLE_TARGET"),
            "DONE",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(fb_rep.replacements, 1);
        assert!(!fb_rep.choice_updated && fb_rep.fallback_updated);
        assert_eq!(fb_updated.matches("PROTECTED_TARGET").count(), 1);
        assert_eq!(fb_updated.matches("DONE").count(), 1);
        assert!(!fb_updated.contains("EDITABLE_TARGET"));
        wordx_span::verify_well_formed_part_xml(&fb_updated).unwrap();
    }

    #[test]
    fn prefix_growth_with_early_field_does_not_scale_textbox_or_split_context_work() {
        use crate::edit::ParaSelector;
        use crate::edit_split::{SplitParaOptions, edit_split_paragraph};

        // Compare 200 KB vs 2 MB prefixes (10x growth) with an early <w:fldChar>.
        // Measure the context-sensitive per-paragraph work (replace_in_para_span / patch_txbx_content_full
        // and replace_textbox_text with vs without an early field) so the assertion stays deterministic
        // even under debug/fast-test builds.
        let small_doc = build_prefixed_textbox_and_trailing_para_doc(100_000, 12);
        let large_doc = build_prefixed_textbox_and_trailing_para_doc(1_000_000, 12);
        let small_idx = DocumentIndex::parse(&small_doc).unwrap();
        let large_idx = DocumentIndex::parse(&large_doc).unwrap();

        let measure_textbox_patch_ops = |doc: &str, idx: &DocumentIndex| -> std::time::Duration {
            let tb = &idx.textboxes[0];
            let fb_span = tb.fallback_content_span.unwrap();
            let choice_spans: Vec<ByteSpan> = tb.paragraphs.iter().map(|p| p.span).collect();
            let lines: Vec<&str> = (0..12).map(|_| "Updated line").collect();
            let mut rev = TrackChangeBuilder::new("Bench", "2026-01-01T00:00:00Z", 0);

            let t0 = std::time::Instant::now();
            let mut sub_patches = PatchSet::new();
            for p in &tb.paragraphs {
                let c = replace_in_para_span(
                    doc,
                    p.span,
                    idx.incoming_complex_fields(p.span.start),
                    "token_old",
                    "token_new",
                    true,
                    true,
                    RichMode::Plain,
                    true,
                    None,
                    &mut sub_patches,
                )
                .unwrap();
                assert_eq!(c, 1);
            }
            let fb_cf = scan_container_incoming_complex_fields(doc, fb_span).unwrap();
            for s in &tb.fallback_para_spans {
                let c = replace_in_para_span(
                    doc,
                    *s,
                    lookup_incoming_cf(&fb_cf, s.start),
                    "token_old",
                    "token_new",
                    true,
                    true,
                    RichMode::Plain,
                    true,
                    None,
                    &mut sub_patches,
                )
                .unwrap();
                assert_eq!(c, 1);
            }
            let mut whole_patches = PatchSet::new();
            patch_txbx_content_full(
                doc,
                tb.choice_content_span.unwrap(),
                &choice_spans,
                &lines,
                RichMode::Plain,
                Some(&mut rev),
                &mut whole_patches,
            )
            .unwrap();
            patch_txbx_content_full(
                doc,
                fb_span,
                &tb.fallback_para_spans,
                &lines,
                RichMode::Plain,
                Some(&mut rev),
                &mut whole_patches,
            )
            .unwrap();
            t0.elapsed()
        };

        // Warm up once, then measure.
        let _ = measure_textbox_patch_ops(&small_doc, &small_idx);
        let small_dur = measure_textbox_patch_ops(&small_doc, &small_idx);
        let large_dur = measure_textbox_patch_ops(&large_doc, &large_idx);

        // With O(K * N) prefix rescans, 10x prefix growth scales this loop ~10x.
        // With threaded context, both do identical textbox-bounded work (~1x).
        let small_ns = small_dur.as_nanos().max(1);
        let large_ns = large_dur.as_nanos();
        assert!(
            large_ns <= small_ns * 4 + 25_000_000,
            "10x prefix growth scaled textbox context work proportionally: small={small_dur:?}, large={large_dur:?}"
        );

        // Also verify end-to-end anchored split succeeds on the large prefixed document.
        let last_para = large_idx.paragraphs.len() - 1;
        let (_, split_rep) = edit_split_paragraph(
            &large_doc,
            &large_idx,
            &ParaSelector::Index(last_para),
            &SplitParaOptions {
                anchor: Some("before anchor.".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(split_rep.first_para_text.ends_with("before anchor."));
    }
}
