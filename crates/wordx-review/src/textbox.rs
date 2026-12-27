use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::style::{extract_cloned_para_style_template, strip_ppr_ins_del};
use wordx_span::{
    ByteSpan, DocumentIndex, OMML_NS_URI, PatchSet, TextboxParagraphSpan, TextboxSpan,
    ensure_part_xmlns, extract_editable_clusters_with_opts, extract_para_style_template,
    inject_ppr_revision_marker,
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

#[allow(clippy::too_many_arguments)]
fn replace_textbox_substring(
    doc_xml: &str,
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

        if tb.fallback_content_span.is_some() {
            for fb_span in &tb.fallback_para_spans {
                let c = replace_in_para_span(
                    doc_xml,
                    *fb_span,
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
    for fb_span in &tb.fallback_para_spans {
        let c = replace_in_para_span(
            doc_xml,
            *fb_span,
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
                let clusters = extract_editable_clusters_with_opts(doc_xml, p_span, true)?;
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
}
