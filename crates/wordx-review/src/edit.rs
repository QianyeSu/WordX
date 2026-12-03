use serde::{Deserialize, Serialize};
use wordx_cite::detect_citations;
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, EditableRun, ParagraphSpan, PatchSet, RunBuilder,
    RunStyle, escape_xml_text, extract_editable_clusters, extract_editable_clusters_with_opts,
    extract_para_style_template, inject_ppr_revision_marker, space_preserve_attr,
};

use crate::diff::{DiffSpan, diff_token_slices, token_offsets, tokenize_for_diff};
use crate::rich::{
    InlinePiece, RichMode, compile_inline_xml, compile_omml_piece, parse_inline_markup,
};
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
                let idx = t.trim_start_matches('p').parse::<usize>().map_err(|_| {
                    ReviewError::Edit(format!(
                        "invalid paragraph selector '{p}' (expected pN, id:HEX, or bm:NAME)"
                    ))
                })?;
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

    /// Parses either an explicit selector (`pN`, `N`, `id:HEX`, `bm:NAME`) or anchor text.
    pub fn from_flexible(raw: &str) -> Result<Self, ReviewError> {
        let t = raw.trim();
        let is_para = t.starts_with("id:")
            || t.starts_with("bm:")
            || (t.starts_with('p') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()))
            || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()));
        if is_para {
            Self::from_args(Some(t), None)
        } else {
            Self::from_args(None, Some(t))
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
    pub word_diff: bool,
    pub preserve_heading_props: bool,
}

impl Default for EditOptions {
    fn default() -> Self {
        Self {
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        }
    }
}

impl EditOptions {
    pub fn resolved_date(&self) -> String {
        self.date_iso
            .clone()
            .unwrap_or_else(crate::time_util::utc_now_iso8601)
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
        ParaSelector::Index(i) => index.paragraphs.get(*i).ok_or_else(|| {
            ReviewError::Edit(format!(
                "paragraph index p{i} out of range (0..{})",
                index.paragraphs.len()
            ))
        }),
        ParaSelector::ParaId(hex) => index
            .paragraphs
            .iter()
            .find(|p| {
                p.para_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(hex))
            })
            .ok_or_else(|| {
                ReviewError::Edit(format!("no paragraph found with w14:paraId '{hex}'"))
            }),
        ParaSelector::Bookmark(name) => {
            let bm = index
                .bookmarks
                .iter()
                .find(|b| b.name == *name)
                .ok_or_else(|| ReviewError::Edit(format!("bookmark '{name}' not found")))?;
            let pidx = bm.para_idx.ok_or_else(|| {
                ReviewError::Edit(format!("bookmark '{name}' is not inside a paragraph"))
            })?;
            index.paragraphs.get(pidx).ok_or_else(|| {
                ReviewError::Edit(format!("bookmark '{name}' paragraph index out of range"))
            })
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
                    let ids: Vec<String> = matches
                        .iter()
                        .take(6)
                        .map(|p| format!("p{}", p.index))
                        .collect();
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

fn emit_cluster_slice(
    cluster: &EditableCluster,
    run_offsets: &[(usize, usize)],
    start: usize,
    end: usize,
    is_del: bool,
) -> String {
    let mut out = String::new();
    if start >= end {
        return out;
    }
    for (idx, r) in cluster.runs.iter().enumerate() {
        let (rs, re) = run_offsets[idx];
        if re <= start || rs >= end {
            continue;
        }
        let slice_s = start.saturating_sub(rs);
        let slice_e = end.min(re) - rs;
        if slice_s < slice_e {
            out.push_str(&build_run_with_rpr(
                r.rpr_xml.as_deref(),
                &r.text[slice_s..slice_e],
                is_del,
            ));
        }
    }
    out
}

fn find_rpr_at_cluster_offset<'a>(
    cluster: &'a EditableCluster,
    run_offsets: &[(usize, usize)],
    abs_offset: usize,
) -> Option<Option<&'a str>> {
    for (idx, r) in cluster.runs.iter().enumerate() {
        let (rs, re) = run_offsets[idx];
        if abs_offset >= rs && abs_offset < re {
            return Some(r.rpr_xml.as_deref());
        }
    }
    None
}

fn rpr_at_cluster_offset<'a>(
    cluster: &'a EditableCluster,
    run_offsets: &[(usize, usize)],
    abs_offset: usize,
) -> Option<&'a str> {
    find_rpr_at_cluster_offset(cluster, run_offsets, abs_offset).flatten()
}

/// Overlays font, size, and color attributes from a verbatim `<w:rPr>` onto `default_style`
/// so explicit inline markup (`**bold**`, `*italic*`, `^sup^`, `~sub~`) inherits the matched
/// run's typography instead of reverting to the paragraph's first-run style.
fn overlay_run_style(default_style: &RunStyle, base_rpr: Option<&str>) -> RunStyle {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut style = default_style.clone();
    let Some(rpr_xml) = base_rpr else {
        return style;
    };

    let mut reader = Reader::from_str(rpr_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:rFonts" => {
                    for a in e.attributes().flatten() {
                        let val = wordx_span::decode_attr_value(&a)
                            .map(|v| v.into_owned())
                            .unwrap_or_else(|_| a.value.to_string());
                        if val.is_empty() {
                            continue;
                        }
                        match a.key.as_ref() {
                            "w:ascii" | "w:hAnsi" => style.font = val,
                            "w:eastAsia" => style.east_asia_font = Some(val),
                            _ => {}
                        }
                    }
                }
                "w:sz" => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            if let Ok(v) = a.value.parse::<u16>() {
                                style.size_half_pt = v;
                            }
                        }
                    }
                }
                "w:color" => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == "w:val" {
                            let val = wordx_span::decode_attr_value(&a)
                                .map(|v| v.into_owned())
                                .unwrap_or_else(|_| a.value.to_string());
                            if val.eq_ignore_ascii_case("auto") || val.is_empty() {
                                style.color = None;
                            } else {
                                style.color = Some(val);
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(_) => {}
        }
    }
    style
}

fn replacement_contains_math(text: &str, mode: RichMode) -> Result<bool, ReviewError> {
    if mode == RichMode::Plain {
        return Ok(false);
    }
    let pieces = parse_inline_markup(text)?;
    Ok(pieces
        .iter()
        .any(|p| matches!(p, InlinePiece::Math(_) | InlinePiece::DisplayMath(_))))
}

/// Compiles replacement inline text into WordprocessingML `<w:r>` + `<m:oMath>` nodes,
/// preserving the matched run's verbatim `<w:rPr>` (`base_rpr`) on plain text runs.
///
/// - In [`RichMode::Plain`], emits literal text with `base_rpr` verbatim (wrapped in `<w:ins>`
///   when `track` is `Some`).
/// - In [`RichMode::Markup`], unstyled plain runs preserve `base_rpr` verbatim, explicit inline
///   markdown (`**bold**`, `*italic*`, `^sup^`, `~sub~`) applies styling over `base_rpr` +
///   `default_style`, and `<m:oMath>` / `<m:oMathPara>` nodes are always flushed outside `<w:ins>`.
fn compile_inline_with_rpr(
    text: &str,
    base_rpr: Option<&str>,
    default_style: &RunStyle,
    mode: RichMode,
    mut track: Option<&mut TrackChangeBuilder>,
) -> Result<String, ReviewError> {
    if text.is_empty() {
        return Ok(String::new());
    }

    if mode == RichMode::Plain {
        let run_xml = build_run_with_rpr(base_rpr, text, false);
        return match track {
            Some(tb) => tb.wrap_insertion(&run_xml),
            None => Ok(run_xml),
        };
    }

    let pieces = parse_inline_markup(text)?;
    let styled_base = overlay_run_style(default_style, base_rpr);
    let mut out = String::new();
    let mut buffered_runs = String::new();

    let flush_runs = |buf: &mut String,
                      out: &mut String,
                      track: &mut Option<&mut TrackChangeBuilder>|
     -> Result<(), ReviewError> {
        if buf.is_empty() {
            return Ok(());
        }
        match track.as_deref_mut() {
            Some(tb) => out.push_str(&tb.wrap_insertion(buf)?),
            None => out.push_str(buf),
        }
        buf.clear();
        Ok(())
    };

    for piece in pieces {
        match piece {
            InlinePiece::Run {
                text,
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            } => {
                if !text.is_empty() {
                    buffered_runs.push_str(&build_run_with_rpr(base_rpr, &text, false));
                }
            }
            InlinePiece::Run {
                text,
                bold,
                italic,
                sup,
                sub,
            } => {
                if text.is_empty() {
                    continue;
                }
                let rb = RunBuilder::from_style(text, &styled_base)
                    .bold(bold)
                    .italic(italic)
                    .superscript(sup)
                    .subscript(sub);
                buffered_runs.push_str(&rb.build_xml());
            }
            InlinePiece::Math(latex) => {
                flush_runs(&mut buffered_runs, &mut out, &mut track)?;
                out.push_str(&compile_omml_piece(&latex, false)?);
            }
            InlinePiece::DisplayMath(latex) => {
                flush_runs(&mut buffered_runs, &mut out, &mut track)?;
                out.push_str(&compile_omml_piece(&latex, true)?);
            }
        }
    }

    flush_runs(&mut buffered_runs, &mut out, &mut track)?;
    Ok(out)
}

#[derive(Debug, Clone)]
enum RichDiffTok {
    Plain(String),
    Styled {
        text: String,
        bold: bool,
        italic: bool,
        sup: bool,
        sub: bool,
    },
    Math(String),
    DisplayMath(String),
}

fn build_rich_diff_tokens(new_text: &str, mode: RichMode) -> Result<Vec<RichDiffTok>, ReviewError> {
    if mode == RichMode::Plain {
        return Ok(tokenize_for_diff(new_text)
            .into_iter()
            .map(|t| RichDiffTok::Plain(t.to_string()))
            .collect());
    }
    let pieces = parse_inline_markup(new_text)?;
    let mut out = Vec::new();
    for piece in pieces {
        match piece {
            InlinePiece::Run {
                text,
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            } => {
                for tok in tokenize_for_diff(&text) {
                    out.push(RichDiffTok::Plain(tok.to_string()));
                }
            }
            InlinePiece::Run {
                text,
                bold,
                italic,
                sup,
                sub,
            } => {
                if !text.is_empty() {
                    out.push(RichDiffTok::Styled {
                        text,
                        bold,
                        italic,
                        sup,
                        sub,
                    });
                }
            }
            InlinePiece::Math(latex) => out.push(RichDiffTok::Math(latex)),
            InlinePiece::DisplayMath(latex) => out.push(RichDiffTok::DisplayMath(latex)),
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn emit_word_diff_tracked_rich<'a, F, G>(
    old_slice: &str,
    new_text: &str,
    mode: RichMode,
    default_style: &RunStyle,
    default_rpr_fallback: Option<&'a str>,
    emit_old_range: F,
    rpr_at_old_offset: G,
    tb: &mut TrackChangeBuilder,
) -> Result<String, ReviewError>
where
    F: Fn(usize, usize, bool) -> String,
    G: Fn(usize) -> Option<Option<&'a str>>,
{
    let old_toks = tokenize_for_diff(old_slice);
    let old_offs = token_offsets(old_slice, &old_toks);
    let new_toks = build_rich_diff_tokens(new_text, mode)?;

    let spans = diff_token_slices(
        &old_toks,
        &new_toks,
        |old_s, new_tok| matches!(new_tok, RichDiffTok::Plain(ns) if ns == old_s),
        |slice| slice.iter().all(|t| t.chars().all(char::is_whitespace)),
    );

    let mut out = String::new();
    let mut last_old_pos = 0usize;

    for span in spans {
        match span {
            DiffSpan::Equal {
                old_start, old_end, ..
            } => {
                let bs = old_offs[old_start].0;
                let be = old_offs[old_end - 1].1;
                out.push_str(&emit_old_range(bs, be, false));
                last_old_pos = be;
            }
            DiffSpan::Delete { old_start, old_end } => {
                let bs = old_offs[old_start].0;
                let be = old_offs[old_end - 1].1;
                let del_inner = emit_old_range(bs, be, true);
                if !del_inner.is_empty() {
                    out.push_str(&tb.wrap_deletion(&del_inner)?);
                }
                last_old_pos = be;
            }
            DiffSpan::Insert { new_start, new_end } => {
                let probe = last_old_pos.saturating_sub(1);
                let plain_rpr = rpr_at_old_offset(probe).unwrap_or(default_rpr_fallback);
                let styled_base = overlay_run_style(default_style, plain_rpr);
                let mut buffered_runs = String::new();
                let mut plain_buf = String::new();

                let flush_plain = |pbuf: &mut String, rbuf: &mut String| {
                    if !pbuf.is_empty() {
                        rbuf.push_str(&build_run_with_rpr(plain_rpr, pbuf, false));
                        pbuf.clear();
                    }
                };
                let flush_ins = |rbuf: &mut String,
                                 dst: &mut String,
                                 builder: &mut TrackChangeBuilder|
                 -> Result<(), ReviewError> {
                    if !rbuf.is_empty() {
                        dst.push_str(&builder.wrap_insertion(rbuf)?);
                        rbuf.clear();
                    }
                    Ok(())
                };

                for tok in &new_toks[new_start..new_end] {
                    match tok {
                        RichDiffTok::Plain(s) => plain_buf.push_str(s),
                        RichDiffTok::Styled {
                            text,
                            bold,
                            italic,
                            sup,
                            sub,
                        } => {
                            flush_plain(&mut plain_buf, &mut buffered_runs);
                            let rb = RunBuilder::from_style(text, &styled_base)
                                .bold(*bold)
                                .italic(*italic)
                                .superscript(*sup)
                                .subscript(*sub);
                            buffered_runs.push_str(&rb.build_xml());
                        }
                        RichDiffTok::Math(latex) => {
                            flush_plain(&mut plain_buf, &mut buffered_runs);
                            flush_ins(&mut buffered_runs, &mut out, tb)?;
                            out.push_str(&compile_omml_piece(latex, false)?);
                        }
                        RichDiffTok::DisplayMath(latex) => {
                            flush_plain(&mut plain_buf, &mut buffered_runs);
                            flush_ins(&mut buffered_runs, &mut out, tb)?;
                            out.push_str(&compile_omml_piece(latex, true)?);
                        }
                    }
                }
                flush_plain(&mut plain_buf, &mut buffered_runs);
                flush_ins(&mut buffered_runs, &mut out, tb)?;
            }
        }
    }
    Ok(out)
}

fn gap_is_cross_format_safe(gap_xml: &str) -> bool {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(gap_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => return true,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if !matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:proofErr" | "w:noProof" | "w:rPr"
                ) {
                    return false;
                }
            }
            Ok(Event::End(ref e)) => {
                if !matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:proofErr" | "w:noProof" | "w:rPr"
                ) {
                    return false;
                }
            }
            Ok(Event::Text(ref e)) => {
                if !e.as_ref().bytes().all(|b| b.is_ascii_whitespace()) {
                    return false;
                }
            }
            Ok(_) => {}
            Err(_) => {
                // Unbalanced gap XML fragment (e.g. `</w:ins>` closing prev or `<w:ins ...>` opening next):
                // inspect tag names directly without rejecting unbalanced open/close across boundaries.
                return gap_fragment_tags_safe(gap_xml);
            }
        }
    }
}

fn gap_fragment_tags_safe(gap_xml: &str) -> bool {
    let mut rest = gap_xml;
    while let Some(lt) = rest.find('<') {
        if !rest[..lt].trim().is_empty() {
            return false;
        }
        let Some(gt) = rest[lt..].find('>') else {
            return false;
        };
        let tag = rest[lt + 1..lt + gt].trim();
        let tag_name = tag
            .trim_start_matches('/')
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if !matches!(tag_name, "w:ins" | "w:proofErr" | "w:noProof") {
            return false;
        }
        rest = &rest[lt + gt + 1..];
    }
    rest.trim().is_empty()
}

/// Surgically replaces `old_text` inside the selected paragraph while keeping
/// Zotero/EndNote fields, equations, figures, `<w:sdt>` controls, and untouched runs byte-identical.
/// Automatically spans cross-format run boundaries, `<w:proofErr/>` markers, and
/// `<w:ins>` cluster boundaries when no protected barrier sits in between.
pub fn edit_replace_text(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    edit_replace_text_with_opts(
        doc_xml,
        index,
        selector,
        old_text,
        new_text,
        replace_all,
        false,
        opts,
    )
}

/// Same as [`edit_replace_text`], with an opt-in `include_sdt` toggle allowing
/// replacement inside non-citation `<w:sdtContent>` inline controls.
#[allow(clippy::too_many_arguments)]
pub fn edit_replace_text_with_opts(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    include_sdt: bool,
    opts: &EditOptions,
) -> Result<(String, EditReport), ReviewError> {
    if old_text.is_empty() {
        return Err(ReviewError::Edit("old_text cannot be empty".to_string()));
    }

    let para = resolve_paragraph(index, selector)?;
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
    let count = replace_in_para_span(
        doc_xml,
        para.span,
        old_text,
        new_text,
        replace_all,
        include_sdt,
        opts.mode,
        opts.word_diff,
        tb.as_mut(),
        &mut patches,
    )?;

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
pub(crate) fn replace_in_para_span(
    doc_xml: &str,
    para_span: ByteSpan,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    include_sdt: bool,
    mode: RichMode,
    word_diff: bool,
    mut tb: Option<&mut TrackChangeBuilder>,
    patches: &mut PatchSet,
) -> Result<usize, ReviewError> {
    let clusters = extract_editable_clusters_with_opts(doc_xml, para_span, include_sdt)?;
    let tpl = extract_para_style_template(para_span.slice(doc_xml));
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
                mode,
                word_diff,
                tb.as_deref_mut(),
            )?;
            patches.replace(span, replacement);
            count += 1;
        } else {
            // Multiple matches inside the same cluster: rebuild across the cluster's runs,
            // preserving each run's individual <w:rPr>.
            let first_run = &cluster.runs[0];
            let last_run = cluster.runs.last().unwrap();
            let mut rebuilt = String::new();
            let mut cursor = 0usize;

            if let Some(ins) = &cluster.ins_wrapper {
                // Close outer <w:ins> only if we need tracked <w:del> or <m:oMath> splitting.
                let needs_ins_split = tb.is_some() || replacement_contains_math(new_text, mode)?;
                if needs_ins_split {
                    let at_ins_start = match_ranges[0].0 == 0
                        && first_run.run_span.start == ins.ins_span.start + ins.open_tag.len();
                    let at_ins_end = match_ranges.last().unwrap().1 == hay.len()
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
                    let mut ins_open = !at_ins_start;

                    for (m_start, m_end) in &match_ranges {
                        let seg_before =
                            emit_cluster_slice(cluster, &run_offsets, cursor, *m_start, false);
                        if !seg_before.is_empty() {
                            if !ins_open {
                                rebuilt.push_str(&ins.open_tag);
                                ins_open = true;
                            }
                            rebuilt.push_str(&seg_before);
                        }
                        if ins_open {
                            rebuilt.push_str("</w:ins>");
                            ins_open = false;
                        }
                        let match_rpr = rpr_at_cluster_offset(cluster, &run_offsets, *m_start);
                        if let Some(tb_ref) = tb.as_deref_mut() {
                            let del_inner =
                                emit_cluster_slice(cluster, &run_offsets, *m_start, *m_end, true);
                            rebuilt.push_str(&tb_ref.wrap_deletion(&del_inner)?);
                            rebuilt.push_str(&compile_inline_with_rpr(
                                new_text,
                                match_rpr,
                                &tpl.run_style,
                                mode,
                                Some(tb_ref),
                            )?);
                        } else {
                            rebuilt.push_str(&compile_inline_with_rpr(
                                new_text,
                                match_rpr,
                                &tpl.run_style,
                                mode,
                                None,
                            )?);
                        }
                        cursor = *m_end;
                    }
                    let tail = emit_cluster_slice(cluster, &run_offsets, cursor, hay.len(), false);
                    if !tail.is_empty() {
                        if !ins_open {
                            rebuilt.push_str(&ins.open_tag);
                            ins_open = true;
                        }
                        rebuilt.push_str(&tail);
                    }
                    if !at_ins_end && !ins_open {
                        rebuilt.push_str(&ins.open_tag);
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
                    count += match_ranges.len();
                    continue 'cluster_loop;
                }
            }

            for (m_start, m_end) in &match_ranges {
                let seg_before = emit_cluster_slice(cluster, &run_offsets, cursor, *m_start, false);
                if !seg_before.is_empty() {
                    rebuilt.push_str(&seg_before);
                }
                let match_rpr = rpr_at_cluster_offset(cluster, &run_offsets, *m_start);
                if let Some(tb_ref) = tb.as_deref_mut() {
                    if word_diff {
                        let old_slice = &hay[*m_start..*m_end];
                        let tracked_diff = emit_word_diff_tracked_rich(
                            old_slice,
                            new_text,
                            mode,
                            &tpl.run_style,
                            match_rpr,
                            |os, oe, is_del| {
                                emit_cluster_slice(
                                    cluster,
                                    &run_offsets,
                                    *m_start + os,
                                    *m_start + oe,
                                    is_del,
                                )
                            },
                            |local_off| {
                                find_rpr_at_cluster_offset(
                                    cluster,
                                    &run_offsets,
                                    *m_start + local_off,
                                )
                            },
                            tb_ref,
                        )?;
                        rebuilt.push_str(&tracked_diff);
                    } else {
                        let del_inner =
                            emit_cluster_slice(cluster, &run_offsets, *m_start, *m_end, true);
                        rebuilt.push_str(&tb_ref.wrap_deletion(&del_inner)?);
                        rebuilt.push_str(&compile_inline_with_rpr(
                            new_text,
                            match_rpr,
                            &tpl.run_style,
                            mode,
                            Some(tb_ref),
                        )?);
                    }
                } else {
                    rebuilt.push_str(&compile_inline_with_rpr(
                        new_text,
                        match_rpr,
                        &tpl.run_style,
                        mode,
                        None,
                    )?);
                }
                cursor = *m_end;
            }
            let tail = emit_cluster_slice(cluster, &run_offsets, cursor, hay.len(), false);
            if !tail.is_empty() {
                rebuilt.push_str(&tail);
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

    // Cross-cluster fallback when a phrase spans across <w:ins> boundaries
    // without crossing any protected barrier (fields, math, deletions, drawings, tabs).
    if count == 0 && clusters.len() > 1 {
        count = apply_cross_cluster_replace(
            doc_xml,
            &clusters,
            old_text,
            new_text,
            replace_all,
            &tpl.run_style,
            mode,
            word_diff,
            tb.as_deref_mut(),
            patches,
        )?;
    }

    Ok(count)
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
    word_diff: bool,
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
        if cluster.ins_wrapper.is_none() && word_diff {
            let old_slice = &cluster.combined_text[m_start..m_end];
            let mid = emit_word_diff_tracked_rich(
                old_slice,
                new_text,
                mode,
                default_style,
                first_run.rpr_xml.as_deref(),
                |os, oe, is_del| {
                    emit_cluster_slice(cluster, run_offsets, m_start + os, m_start + oe, is_del)
                },
                |local_off| find_rpr_at_cluster_offset(cluster, run_offsets, m_start + local_off),
                tb,
            )?;
            let mut out = String::new();
            out.push_str(&prefix_xml);
            out.push_str(&mid);
            out.push_str(&suffix_xml);
            return Ok((
                ByteSpan {
                    start: first_run.run_span.start,
                    end: last_run.run_span.end,
                },
                out,
            ));
        }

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
        let ins_xml = compile_inline_with_rpr(
            new_text,
            first_run.rpr_xml.as_deref(),
            default_style,
            mode,
            Some(tb),
        )?;

        if let Some(ins) = &cluster.ins_wrapper {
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
    let mid_xml = compile_inline_with_rpr(
        new_text,
        first_run.rpr_xml.as_deref(),
        default_style,
        mode,
        None,
    )?;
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

#[allow(clippy::too_many_arguments)]
fn apply_cross_cluster_replace(
    doc_xml: &str,
    clusters: &[EditableCluster],
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    default_style: &RunStyle,
    mode: RichMode,
    word_diff: bool,
    mut track: Option<&mut TrackChangeBuilder>,
    patches: &mut PatchSet,
) -> Result<usize, ReviewError> {
    // Partition clusters into contiguous groups whose intervening XML contains no protected barriers.
    let mut groups: Vec<&[EditableCluster]> = Vec::new();
    let mut g_start = 0usize;
    for i in 1..clusters.len() {
        let prev_end = clusters[i - 1]
            .runs
            .last()
            .map(|r| r.run_span.end)
            .unwrap_or(0);
        let next_start = clusters[i]
            .runs
            .first()
            .map(|r| r.run_span.start)
            .unwrap_or(0);
        let safe =
            prev_end <= next_start && gap_is_cross_format_safe(&doc_xml[prev_end..next_start]);
        if !safe {
            groups.push(&clusters[g_start..i]);
            g_start = i;
        }
    }
    groups.push(&clusters[g_start..]);

    let mut total_count = 0usize;
    for group in groups {
        if group.len() < 2 {
            continue;
        }
        // Flatten runs across the group while remembering each run's cluster ins_wrapper.
        let mut combined = String::new();
        let mut flat_runs: Vec<(
            &EditableRun,
            Option<&wordx_span::InsWrapperInfo>,
            usize,
            usize,
        )> = Vec::new();
        for c in group {
            for r in &c.runs {
                let s = combined.len();
                combined.push_str(&r.text);
                let e = combined.len();
                flat_runs.push((r, c.ins_wrapper.as_ref(), s, e));
            }
        }
        let mut match_ranges = Vec::new();
        let mut search_from = 0usize;
        while let Some(rel) = combined[search_from..].find(old_text) {
            let ms = search_from + rel;
            let me = ms + old_text.len();
            match_ranges.push((ms, me));
            search_from = me;
            if !replace_all {
                break;
            }
        }
        if match_ranges.is_empty() {
            continue;
        }

        // Group-wide single PatchSet replacement spanning from first affected run (or its ins start)
        // to last affected run (or its ins end), preserving unaffected runs and <w:ins> boundaries.
        let (first_ms, _) = match_ranges[0];
        let (_, last_me) = *match_ranges.last().unwrap();
        let first_idx = flat_runs
            .iter()
            .position(|(_, _, s, e)| *e > first_ms && *s < last_me)
            .unwrap();
        let last_idx = flat_runs
            .iter()
            .rposition(|(_, _, s, e)| *e > first_ms && *s < last_me)
            .unwrap();

        let (first_run, first_ins, f_s, _) = flat_runs[first_idx];
        let (last_run, last_ins, _, l_e) = flat_runs[last_idx];
        let prefix_len = first_ms - f_s;
        let suffix_len = l_e - last_me;

        let patch_start = if let Some(ins) = first_ins {
            if prefix_len == 0
                && first_run.run_span.start == ins.ins_span.start + ins.open_tag.len()
            {
                ins.ins_span.start
            } else {
                first_run.run_span.start
            }
        } else {
            first_run.run_span.start
        };
        let patch_end = if let Some(ins) = last_ins {
            if suffix_len == 0 && last_run.run_span.end + "</w:ins>".len() == ins.ins_span.end {
                ins.ins_span.end
            } else {
                last_run.run_span.end
            }
        } else {
            last_run.run_span.end
        };

        let mut out = String::new();
        let mut cursor = f_s;
        let mut open_ins: Option<&wordx_span::InsWrapperInfo> =
            if patch_start < first_run.run_span.start {
                None
            } else {
                first_ins
            };

        for (ms, me) in &match_ranges {
            emit_flat_slice(
                &flat_runs[first_idx..=last_idx],
                &mut out,
                &mut open_ins,
                cursor,
                *ms,
            );
            if open_ins.is_some() {
                out.push_str("</w:ins>");
                open_ins = None;
            }
            let slice_runs = &flat_runs[first_idx..=last_idx];
            let match_rpr = slice_runs
                .iter()
                .find(|(_, _, rs, re)| *ms >= *rs && *ms < *re)
                .and_then(|(r, _, _, _)| r.rpr_xml.as_deref());
            if let Some(tb_ref) = track.as_deref_mut() {
                let can_word_diff = word_diff
                    && slice_runs
                        .iter()
                        .filter(|(_, _, rs, re)| *re > *ms && *rs < *me)
                        .all(|(_, r_ins, _, _)| r_ins.is_none());
                if can_word_diff {
                    let old_slice = &combined[*ms..*me];
                    let tracked_diff = emit_word_diff_tracked_rich(
                        old_slice,
                        new_text,
                        mode,
                        default_style,
                        match_rpr,
                        |os, oe, is_del| {
                            let s = *ms + os;
                            let e = *ms + oe;
                            let mut buf = String::new();
                            for &(r, _, rs, re) in slice_runs {
                                if re <= s || rs >= e {
                                    continue;
                                }
                                let ss = s.saturating_sub(rs);
                                let se = e.min(re) - rs;
                                if ss < se {
                                    buf.push_str(&build_run_with_rpr(
                                        r.rpr_xml.as_deref(),
                                        &r.text[ss..se],
                                        is_del,
                                    ));
                                }
                            }
                            buf
                        },
                        |local_off| {
                            let target = *ms + local_off;
                            slice_runs
                                .iter()
                                .find(|(_, _, rs, re)| target >= *rs && target < *re)
                                .map(|(r, _, _, _)| r.rpr_xml.as_deref())
                        },
                        tb_ref,
                    )?;
                    out.push_str(&tracked_diff);
                } else {
                    let mut del_runs = String::new();
                    for &(r, _, rs, re) in slice_runs {
                        if re <= *ms || rs >= *me {
                            continue;
                        }
                        let ss = ms.saturating_sub(rs);
                        let se = (*me).min(re) - rs;
                        if ss < se {
                            del_runs.push_str(&build_run_with_rpr(
                                r.rpr_xml.as_deref(),
                                &r.text[ss..se],
                                true,
                            ));
                        }
                    }
                    out.push_str(&tb_ref.wrap_deletion(&del_runs)?);
                    out.push_str(&compile_inline_with_rpr(
                        new_text,
                        match_rpr,
                        default_style,
                        mode,
                        Some(tb_ref),
                    )?);
                }
            } else {
                out.push_str(&compile_inline_with_rpr(
                    new_text,
                    match_rpr,
                    default_style,
                    mode,
                    None,
                )?);
            }
            cursor = *me;
        }
        emit_flat_slice(
            &flat_runs[first_idx..=last_idx],
            &mut out,
            &mut open_ins,
            cursor,
            l_e,
        );

        if patch_end == last_run.run_span.end {
            // Re-open last_ins if the original </w:ins> remains after patch_end.
            if let Some(ins) = last_ins {
                if open_ins.is_none() {
                    out.push_str(&ins.open_tag);
                }
            }
        } else if open_ins.is_some() {
            out.push_str("</w:ins>");
        }

        patches.replace(
            ByteSpan {
                start: patch_start,
                end: patch_end,
            },
            out,
        );
        total_count += match_ranges.len();
        if !replace_all {
            break;
        }
    }

    Ok(total_count)
}

fn emit_flat_slice<'a>(
    slice_runs: &[(
        &'a EditableRun,
        Option<&'a wordx_span::InsWrapperInfo>,
        usize,
        usize,
    )],
    out: &mut String,
    open_ins: &mut Option<&'a wordx_span::InsWrapperInfo>,
    s: usize,
    e: usize,
) {
    if s >= e {
        return;
    }
    for &(r, r_ins, rs, re) in slice_runs {
        if re <= s || rs >= e {
            continue;
        }
        let ss = s.saturating_sub(rs);
        let se = e.min(re) - rs;
        if ss >= se {
            continue;
        }
        if open_ins.map(|x| x.ins_span) != r_ins.map(|x| x.ins_span) {
            if open_ins.is_some() {
                out.push_str("</w:ins>");
            }
            if let Some(new_i) = r_ins {
                out.push_str(&new_i.open_tag);
            }
            *open_ins = r_ins;
        }
        out.push_str(&build_run_with_rpr(
            r.rpr_xml.as_deref(),
            &r.text[ss..se],
            false,
        ));
    }
}

/// Returns `true` when `raw` looks like a heading paragraph style ID
/// (`Heading1`..`Heading9`, `heading 1`..`heading 9`, `"1"`..`"9"`, `"标题 1"`..`"标题 9"`, etc.).
fn is_heading_style_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.len() == 1 && matches!(trimmed.as_bytes()[0], b'1'..=b'9') {
        return true;
    }
    crate::stats::infer_heading_level_from_name(trimmed).is_some()
}

fn should_strip_heading_ppr_child(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match e.name().as_ref() {
        "w:keepNext" | "w:outlineLvl" => true,
        "w:pStyle" => e
            .attributes()
            .flatten()
            .any(|a| a.key.as_ref() == "w:val" && is_heading_style_id(a.value.as_ref())),
        _ => false,
    }
}

/// Strips heading layout flags (`<w:keepNext>` and `<w:outlineLvl>`) and heading
/// `<w:pStyle>` declarations from a cloned `<w:pPr>...</w:pPr>` fragment, collapsing
/// an empty `<w:pPr></w:pPr>` or `<w:pPr/>` to an empty string when no other paragraph
/// properties remain. Body styles (e.g. `BodyText`, `Normal`) are preserved.
fn strip_heading_layout_props(ppr_xml: &str) -> String {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    if ppr_xml.trim().is_empty() {
        return String::new();
    }

    let mut reader = Reader::from_str(ppr_xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut elem_depth: usize = 0;
    let mut strip_depth: usize = 0;
    let mut strip_start: usize = 0;
    let mut has_remaining_child = false;
    let mut saw_root_ppr = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(_) => return ppr_xml.to_string(),
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                let name = e.name();
                if elem_depth == 0 {
                    if name.as_ref() == "w:pPr" {
                        saw_root_ppr = true;
                    }
                    elem_depth = 1;
                    continue;
                }
                if strip_depth > 0 {
                    strip_depth += 1;
                } else if saw_root_ppr && elem_depth == 1 && should_strip_heading_ppr_child(e) {
                    strip_start = ev_start;
                    strip_depth = 1;
                } else if elem_depth == 1 {
                    has_remaining_child = true;
                }
                elem_depth += 1;
            }
            Event::Empty(ref e) => {
                let name = e.name();
                if elem_depth == 0 {
                    if name.as_ref() == "w:pPr" {
                        return String::new();
                    }
                    return ppr_xml.to_string();
                }
                if strip_depth > 0 {
                    continue;
                }
                if saw_root_ppr && elem_depth == 1 && should_strip_heading_ppr_child(e) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if elem_depth == 1 {
                    has_remaining_child = true;
                }
            }
            Event::End(_) => {
                if elem_depth == 0 {
                    continue;
                }
                elem_depth -= 1;
                if strip_depth > 0 {
                    strip_depth -= 1;
                    if strip_depth == 0 {
                        patches.delete(ByteSpan {
                            start: strip_start,
                            end: ev_end,
                        });
                    }
                }
            }
            Event::Text(ref t) => {
                if elem_depth == 1
                    && strip_depth == 0
                    && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace())
                {
                    has_remaining_child = true;
                }
            }
            Event::CData(_) | Event::GeneralRef(_) | Event::Comment(_) => {
                if elem_depth == 1 && strip_depth == 0 {
                    has_remaining_child = true;
                }
            }
            _ => {}
        }
    }

    if saw_root_ppr && !has_remaining_child {
        return String::new();
    }
    if patches.is_empty() {
        return ppr_xml.to_string();
    }
    patches
        .apply(ppr_xml)
        .unwrap_or_else(|_| ppr_xml.to_string())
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
    let base_ppr = if opts.preserve_heading_props {
        tpl.p_pr_xml
    } else {
        strip_heading_layout_props(&tpl.p_pr_xml)
    };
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
        inject_ppr_revision_marker(&base_ppr, "ins", p_rev_id, &opts.author, &date_iso)
    } else {
        base_ppr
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
    let new_ppr =
        inject_ppr_revision_marker(&tpl.p_pr_xml, "del", p_del_id, &opts.author, &date_iso);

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

    #[test]
    fn cross_format_and_prooferr_replace_preserves_unaffected_runs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Adaptive </w:t></w:r>"#,
            r#"<w:proofErr w:type="spellStart"/>"#,
            r#"<w:r><w:rPr><w:b/><w:bCs/></w:rPr><w:t>solver</w:t></w:r>"#,
            r#"<w:proofErr w:type="spellEnd"/>"#,
            r#"<w:r><w:t xml:space="preserve"> converges steadily.</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Adaptive solver",
            "Newton **method**",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(
            updated.contains(r#"<w:r><w:t xml:space="preserve"> converges steadily.</w:t></w:r>"#)
        );
        assert!(updated.contains("<w:b/><w:bCs/>"));
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(
            idx2.paragraphs[0].final_text,
            "Newton method converges steadily."
        );
    }

    #[test]
    fn cross_cluster_replace_across_ins_and_replace_all_preserve_rpr() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Adaptive </w:t></w:r>"#,
            r#"<w:ins w:id="5" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:rPr><w:b/></w:rPr><w:t>solver</w:t></w:r></w:ins>"#,
            r#"<w:r><w:t xml:space="preserve"> converges.</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            author: "B".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Adaptive solver",
            "Linear scheme",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "Linear scheme converges.");

        // Also check replace_all=true across runs with distinct rPr.
        let doc_multi = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>foo </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>mid </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>foo end</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx_m = DocumentIndex::parse(doc_multi).unwrap();
        let (u_m, rep_m) = edit_replace_text(
            doc_multi,
            &idx_m,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts,
        )
        .unwrap();
        assert_eq!(rep_m.replacements, 2);
        assert!(
            u_m.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">mid </w:t></w:r>"#)
        );
        assert_eq!(
            DocumentIndex::parse(&u_m).unwrap().paragraphs[0].final_text,
            "bar mid bar end"
        );
    }

    #[test]
    fn textbox_paragraph_resolve_replace_and_insert_skip_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>"#,
            r#"<w:p><w:r><w:t>Body intro</w:t></w:r></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><w:txbxContent>"#,
            r#"<w:p w14:paraId="BB112233"><w:r><w:t>Box alpha text</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:txbxContent>"#,
            r#"<w:p><w:r><w:t>Box alpha text</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></w:pict></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let tb_para = resolve_paragraph(&idx, &ParaSelector::Anchor("Box alpha".into())).unwrap();
        assert!(tb_para.in_textbox);
        assert_eq!(tb_para.para_id.as_deref(), Some("BB112233"));

        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u1, _) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::ParaId("BB112233".into()),
            "alpha",
            "beta",
            false,
            &opts,
        )
        .unwrap();
        let idx1 = DocumentIndex::parse(&u1).unwrap();
        assert_eq!(idx1.paragraphs[tb_para.index].final_text, "Box beta text");
        // Fallback branch remains completely untouched.
        assert!(u1.contains("<mc:Fallback><w:pict><w:txbxContent><w:p><w:r><w:t>Box alpha text</w:t></w:r></w:p></w:txbxContent></w:pict></mc:Fallback>"));

        let (u2, _) = edit_insert_paragraph(
            &u1,
            &idx1,
            &ParaSelector::Index(tb_para.index),
            false,
            "Second box line",
            &opts,
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&u2).unwrap();
        assert_eq!(idx2.paragraphs.len(), 4);
        assert!(idx2.paragraphs[3].in_textbox);
        assert_eq!(idx2.paragraphs[3].final_text, "Second box line");
    }

    #[test]
    fn include_sdt_replace_edits_inline_sdt_preserving_sdt_pr() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Name: </w:t></w:r>"#,
            r#"<w:sdt><w:sdtPr><w:tag w:val="AuthorName"/></w:sdtPr><w:sdtContent><w:r><w:t>Old Name</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "Editor".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        assert!(
            edit_replace_text(
                doc,
                &idx,
                &ParaSelector::Index(0),
                "Old Name",
                "New Name",
                false,
                &opts
            )
            .is_err()
        );

        let (updated, rep) = edit_replace_text_with_opts(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Old Name",
            "New Name",
            false,
            true,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(updated.contains(r#"<w:sdtPr><w:tag w:val="AuthorName"/></w:sdtPr>"#));
        assert!(updated.contains("New Name"));
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "Name: New Name");
    }

    #[test]
    fn word_diff_replace_emits_minimal_tracked_ops_preserving_whitespace_and_rpr() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t>Here we analyze weak trends</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // Word-level minimal diff (default word_diff: true, works in both Plain and plain Markup).
        let opts_wd = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Here we analyze weak trends",
            "Here we quantify weak trends",
            false,
            &opts_wd,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        assert!(updated.contains(&format!(
            r#"<w:r>{rpr}<w:t xml:space="preserve">Here we </w:t></w:r>"#
        )));
        assert!(updated.contains(&format!(
            r#"<w:r>{rpr}<w:delText>analyze</w:delText></w:r></w:del>"#
        )));
        assert!(updated.contains(&format!(r#"<w:r>{rpr}<w:t>quantify</w:t></w:r></w:ins>"#)));
        assert!(updated.contains(&format!(
            r#"<w:r>{rpr}<w:t xml:space="preserve"> weak trends</w:t></w:r>"#
        )));
        assert!(!updated.contains("<w:delText>Here we analyze weak trends</w:delText>"));
        assert!(updated.contains("<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"));

        let idx_wd = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(
            idx_wd.paragraphs[0].original_text,
            "Here we analyze weak trends"
        );
        assert_eq!(
            idx_wd.paragraphs[0].final_text,
            "Here we quantify weak trends"
        );
        assert_eq!(idx_wd.math_spans.len(), 1);
        assert!(!idx_wd.math_spans[0].wrapped_in_revision);

        let (accepted, _) = crate::accept::accept_all_revisions(&updated, &idx_wd).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[0].final_text,
            "Here we quantify weak trends"
        );
        let (rejected, _) = crate::accept::reject_all_revisions(&updated, &idx_wd).unwrap();
        assert_eq!(
            DocumentIndex::parse(&rejected).unwrap().paragraphs[0].final_text,
            "Here we analyze weak trends"
        );

        // Fallback when word_diff == false emits whole-span <w:del> + <w:ins>.
        let opts_whole = EditOptions {
            word_diff: false,
            ..opts_wd
        };
        let (whole_doc, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Here we analyze weak trends",
            "Here we quantify weak trends",
            false,
            &opts_whole,
        )
        .unwrap();
        assert!(whole_doc.contains("<w:delText>Here we analyze weak trends</w:delText>"));
        assert!(whole_doc.contains("<w:t>Here we quantify weak trends</w:t>"));
    }

    #[test]
    fn rich_word_diff_preserves_unchanged_words_subscript_and_flushes_omath_outside_ins() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t>We report old metric trends during 2010–2015 across runs.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let new_rich = r"We report *p* < 0.01 metric ($\alpha_{k}$) trends for CO~2~ during 2020–2025 across runs.";
        let (updated, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "We report old metric trends during 2010–2015 across runs.",
            new_rich,
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        // Unchanged prefix/middle/suffix remain outside <w:del> and <w:ins>.
        assert!(updated.contains(r#"<w:t xml:space="preserve">We report </w:t></w:r><w:del "#));
        assert!(updated.contains(r#"<w:t xml:space="preserve"> across runs.</w:t></w:r>"#));
        assert!(!updated.contains("<w:delText>We report old metric trends"));
        // Rich formatting inside <w:ins>: italic *p* and subscript CO~2~.
        assert!(updated.contains("<w:i/><w:iCs/>"));
        assert!(updated.contains(r#"<w:vertAlign w:val="subscript"/>"#));
        // En-dash token is reused outside revisions between minimal numeric replacements.
        assert!(updated.contains("<w:t>2020</w:t>"));
        assert!(updated.contains("<w:t>\u{2013}</w:t>"));
        assert!(updated.contains("<w:t>2025</w:t>"));

        // <m:oMath> must sit directly under <w:p> outside <w:ins>.
        let parsed = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(parsed.math_spans.len(), 1);
        assert!(!parsed.math_spans[0].wrapped_in_revision);

        let (accepted, _) = crate::accept::accept_all_revisions(&updated, &parsed).unwrap();
        let acc_text = DocumentIndex::parse(&accepted).unwrap().paragraphs[0]
            .final_text
            .clone();
        assert!(acc_text.contains("We report p < 0.01 metric ("));
        assert!(acc_text.contains(") trends for CO2 during 2020\u{2013}2025 across runs."));

        // --no-word-diff fallback emits full-span deletion + rich insertion (still flushing OMML outside <w:ins>).
        let opts_whole = EditOptions {
            word_diff: false,
            ..opts
        };
        let (whole_doc, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "We report old metric trends during 2010–2015 across runs.",
            new_rich,
            false,
            &opts_whole,
        )
        .unwrap();
        assert!(whole_doc.contains(
            "<w:delText>We report old metric trends during 2010\u{2013}2015 across runs.</w:delText>"
        ));
        let whole_idx = DocumentIndex::parse(&whole_doc).unwrap();
        assert_eq!(whole_idx.math_spans.len(), 1);
        assert!(!whole_idx.math_spans[0].wrapped_in_revision);
    }

    #[test]
    fn cjk_word_diff_reuses_unchanged_characters_outside_revisions() {
        let rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr>"#;
        let old_zh = "实验样本处理流程在高温条件下表现稳定";
        let new_zh = "高温条件下实验样本处理流程显著优化稳定";
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r>{rpr}<w:t>{old_zh}</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            rpr = rpr,
            old_zh = old_zh,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            ..EditOptions::default()
        };

        let (updated, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            old_zh,
            new_zh,
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        // Unchanged CJK runs stay directly in untracked <w:r><w:t>...</w:t></w:r> preserving rPr.
        assert!(updated.contains(&format!("<w:r>{rpr}<w:t>实验样本处理流程</w:t></w:r>")));
        assert!(updated.contains(&format!("<w:r>{rpr}<w:t>稳定</w:t></w:r>")));
        assert!(!updated.contains(&format!("<w:delText>{old_zh}</w:delText>")));

        let parsed = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(parsed.paragraphs[0].original_text, old_zh);
        assert_eq!(parsed.paragraphs[0].final_text, new_zh);

        let (accepted, _) = crate::accept::accept_all_revisions(&updated, &parsed).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[0].final_text,
            new_zh
        );
        let (rejected, _) = crate::accept::reject_all_revisions(&updated, &parsed).unwrap();
        assert_eq!(
            DocumentIndex::parse(&rejected).unwrap().paragraphs[0].final_text,
            old_zh
        );
    }

    #[test]
    fn edit_replace_text_preserves_comment_range_markers_and_refuses_straddling() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Alpha </w:t></w:r>"#,
            r#"<w:commentRangeStart w:id="7"/>"#,
            r#"<w:r><w:t>target phrase</w:t></w:r>"#,
            r#"<w:commentRangeEnd w:id="7"/>"#,
            r#"<w:r><w:commentReference w:id="7"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> omega.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            date_iso: Some("2026-12-01T00:00:00Z".to_string()),
            ..EditOptions::default()
        };

        // Replacing strictly inside the commented cluster preserves commentRangeStart/End/Reference verbatim.
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "target phrase",
            "updated phrase",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(updated.contains(r#"<w:commentRangeStart w:id="7"/>"#));
        assert!(updated.contains(r#"<w:commentRangeEnd w:id="7"/>"#));
        assert!(updated.contains(r#"<w:commentReference w:id="7"/>"#));

        // Straddling across <w:commentRangeStart/> must be refused cleanly rather than wiping comment markers.
        let err = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "Alpha target",
            "Beta target",
            false,
            &opts,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("protected")
                || msg.contains("barrier")
                || msg.contains("boundary")
                || msg.contains("not found")
                || msg.contains("span"),
            "unexpected straddle error: {msg}"
        );
    }

    #[test]
    fn plain_and_markup_replace_preserve_run_rpr_untracked_and_tracked() {
        let base_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let italic_rpr = r#"<w:rPr><w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:i/><w:iCs/><w:color w:val="1F4E79"/><w:sz w:val="22"/><w:szCs w:val="22"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{base_rpr}<w:t xml:space="preserve">Published in </w:t></w:r>"#,
                r#"<w:r>{italic_rpr}<w:t>Journal of Examples</w:t></w:r>"#,
                r#"<w:r><w:t>.</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            base_rpr = base_rpr,
            italic_rpr = italic_rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // 1. Untracked RichMode::Plain preserves verbatim <w:rPr>.
        let opts_plain_untracked = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-02T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_plain, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_plain_untracked,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);
        assert!(u_plain.contains(&format!("<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_plain).unwrap().paragraphs[0].final_text,
            "Published in New Journal."
        );

        // 2. Tracked RichMode::Plain with word_diff = false preserves verbatim <w:rPr> on both <w:del> and <w:ins>.
        let opts_plain_tracked_whole = EditOptions {
            track_changes: true,
            word_diff: false,
            ..opts_plain_untracked.clone()
        };
        let (u_whole, rep_w) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_plain_tracked_whole,
        )
        .unwrap();
        assert_eq!(rep_w.replacements, 1);
        assert!(u_whole.contains(&format!(
            "<w:r>{italic_rpr}<w:delText>Journal of Examples</w:delText></w:r></w:del>"
        )));
        assert!(u_whole.contains(&format!(
            "<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r></w:ins>"
        )));
        let idx_whole = DocumentIndex::parse(&u_whole).unwrap();
        assert_eq!(
            idx_whole.paragraphs[0].original_text,
            "Published in Journal of Examples."
        );
        assert_eq!(
            idx_whole.paragraphs[0].final_text,
            "Published in New Journal."
        );

        // 3. Tracked RichMode::Plain with word_diff = true preserves verbatim <w:rPr>.
        let opts_plain_tracked_wd = EditOptions {
            track_changes: true,
            word_diff: true,
            ..opts_plain_untracked.clone()
        };
        let (u_wd, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_plain_tracked_wd,
        )
        .unwrap();
        assert!(u_wd.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve">New </w:t></w:r></w:ins>"#
        )));
        assert!(u_wd.contains(&format!("<w:r>{italic_rpr}<w:t>Journal</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_wd).unwrap().paragraphs[0].final_text,
            "Published in New Journal."
        );

        // 4. RichMode::Markup preserves base <w:rPr> on plain segments and applies explicit inline markdown.
        let opts_markup_untracked = EditOptions {
            track_changes: false,
            mode: RichMode::Markup,
            ..opts_plain_untracked
        };
        let (u_markup_plain, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_markup_untracked,
        )
        .unwrap();
        assert!(u_markup_plain.contains(&format!("<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r>")));

        let (u_markup_styled, _) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New **Bold** Journal",
            false,
            &opts_markup_untracked,
        )
        .unwrap();
        assert!(u_markup_styled.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve">New </w:t></w:r>"#
        )));
        assert!(u_markup_styled.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve"> Journal</w:t></w:r>"#
        )));
        assert!(u_markup_styled.contains("<w:b/><w:bCs/>"));
        assert!(u_markup_styled.contains(r#"<w:color w:val="1F4E79"/>"#));
        assert!(u_markup_styled.contains(r#"<w:sz w:val="22"/>"#));
        assert!(u_markup_styled.contains("<w:t>Bold</w:t>"));
        assert_eq!(
            DocumentIndex::parse(&u_markup_styled).unwrap().paragraphs[0].final_text,
            "Published in New Bold Journal."
        );
    }

    #[test]
    fn replace_all_preserves_distinct_rpr_across_formatted_and_cross_cluster_runs() {
        let italic_rpr = r#"<w:rPr><w:i/><w:iCs/><w:sz w:val="22"/></w:rPr>"#;
        let bold_rpr = r#"<w:rPr><w:b/><w:bCs/><w:color w:val="0055AA"/></w:rPr>"#;
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">Example one, </w:t></w:r>"#,
                r#"<w:r>{bold_rpr}<w:t xml:space="preserve">Example two, </w:t></w:r>"#,
                r#"<w:r><w:t>Example three.</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            italic_rpr = italic_rpr,
            bold_rpr = bold_rpr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // Untracked replace_all in RichMode::Plain preserves each run's distinct rPr (including None).
        let opts_untracked = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-02T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_untracked, rep) = edit_replace_text(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            "Example",
            "Sample",
            true,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep.replacements, 3);
        assert!(u_untracked.contains(&format!("<w:r>{italic_rpr}<w:t>Sample</w:t></w:r>")));
        assert!(u_untracked.contains(&format!("<w:r>{bold_rpr}<w:t>Sample</w:t></w:r>")));
        assert!(u_untracked.contains("<w:r><w:t>Sample</w:t></w:r>"));
        assert_eq!(
            DocumentIndex::parse(&u_untracked).unwrap().paragraphs[0].final_text,
            "Sample one, Sample two, Sample three."
        );

        // Tracked replace_all with both word_diff=false and word_diff=true preserves each run's rPr.
        for wd in [false, true] {
            let opts_tracked = EditOptions {
                track_changes: true,
                word_diff: wd,
                ..opts_untracked.clone()
            };
            let (u_tracked, rep_t) = edit_replace_text(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                "Example",
                "Sample",
                true,
                &opts_tracked,
            )
            .unwrap();
            assert_eq!(rep_t.replacements, 3);
            assert!(
                u_tracked.contains(&format!("<w:r>{italic_rpr}<w:t>Sample</w:t></w:r></w:ins>"))
            );
            assert!(u_tracked.contains(&format!("<w:r>{bold_rpr}<w:t>Sample</w:t></w:r></w:ins>")));
            assert!(u_tracked.contains("<w:r><w:t>Sample</w:t></w:r></w:ins>"));
            let idx_t = DocumentIndex::parse(&u_tracked).unwrap();
            let (acc, _) = crate::accept::accept_all_revisions(&u_tracked, &idx_t).unwrap();
            assert_eq!(
                DocumentIndex::parse(&acc).unwrap().paragraphs[0].final_text,
                "Sample one, Sample two, Sample three."
            );
            let (rej, _) = crate::accept::reject_all_revisions(&u_tracked, &idx_t).unwrap();
            assert_eq!(
                DocumentIndex::parse(&rej).unwrap().paragraphs[0].final_text,
                "Example one, Example two, Example three."
            );
        }

        // Cross-cluster replace_all across <w:ins> boundaries preserves each match's starting run rPr.
        let doc_cross = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">Old </w:t></w:r>"#,
                r#"<w:ins w:id="1" w:author="AuthorA" w:date="2026-11-01T00:00:00Z"><w:r>{italic_rpr}<w:t>Title</w:t></w:r></w:ins>"#,
                r#"<w:r><w:t xml:space="preserve"> and </w:t></w:r>"#,
                r#"<w:r>{bold_rpr}<w:t xml:space="preserve">Old </w:t></w:r>"#,
                r#"<w:ins w:id="2" w:author="AuthorA" w:date="2026-11-01T00:00:00Z"><w:r>{bold_rpr}<w:t>Title</w:t></w:r></w:ins>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            italic_rpr = italic_rpr,
            bold_rpr = bold_rpr,
        );
        let idx_c = DocumentIndex::parse(&doc_cross).unwrap();
        let (u_cross, rep_c) = edit_replace_text(
            &doc_cross,
            &idx_c,
            &ParaSelector::Index(0),
            "Old Title",
            "New Title",
            true,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep_c.replacements, 2);
        assert!(u_cross.contains(&format!("<w:r>{italic_rpr}<w:t>New Title</w:t></w:r>")));
        assert!(u_cross.contains(&format!("<w:r>{bold_rpr}<w:t>New Title</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_cross).unwrap().paragraphs[0].final_text,
            "New Title and New Title"
        );

        let opts_cross_tracked = EditOptions {
            track_changes: true,
            word_diff: false,
            ..opts_untracked
        };
        let (u_cross_t, rep_ct) = edit_replace_text(
            &doc_cross,
            &idx_c,
            &ParaSelector::Index(0),
            "Old Title",
            "New Title",
            true,
            &opts_cross_tracked,
        )
        .unwrap();
        assert_eq!(rep_ct.replacements, 2);
        assert!(u_cross_t.contains(&format!(
            "<w:r>{italic_rpr}<w:t>New Title</w:t></w:r></w:ins>"
        )));
        assert!(u_cross_t.contains(&format!(
            "<w:r>{bold_rpr}<w:t>New Title</w:t></w:r></w:ins>"
        )));
        assert_eq!(
            DocumentIndex::parse(&u_cross_t).unwrap().paragraphs[0].final_text,
            "New Title and New Title"
        );
    }

    #[test]
    fn replace_inside_existing_ins_cluster_preserves_rpr_and_plain_after_styled() {
        let lead_rpr = r#"<w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="24"/></w:rPr>"#;
        let italic_rpr = r#"<w:rPr><w:i/><w:iCs/><w:sz w:val="22"/></w:rPr>"#;
        let bold_rpr = r#"<w:rPr><w:b/><w:bCs/><w:color w:val="0055AA"/></w:rPr>"#;

        // 1. Single-match replacement inside an existing <w:ins> (untracked and tracked).
        let doc_single = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{lead_rpr}<w:t xml:space="preserve">Lead </w:t></w:r>"#,
                r#"<w:ins w:id="5" w:author="AuthorA" w:date="2026-11-01T00:00:00Z">"#,
                r#"<w:r>{italic_rpr}<w:t>prefix Journal of Examples suffix</w:t></w:r>"#,
                r#"</w:ins>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            lead_rpr = lead_rpr,
            italic_rpr = italic_rpr,
        );
        let idx_s = DocumentIndex::parse(&doc_single).unwrap();

        let opts_untracked = EditOptions {
            track_changes: false,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-02T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (u_s_plain, rep_sp) = edit_replace_text(
            &doc_single,
            &idx_s,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep_sp.replacements, 1);
        assert!(u_s_plain.contains(&format!("<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_s_plain).unwrap().paragraphs[0].final_text,
            "Lead prefix New Journal suffix"
        );

        let opts_tracked = EditOptions {
            track_changes: true,
            ..opts_untracked.clone()
        };
        let (u_s_tracked, rep_st) = edit_replace_text(
            &doc_single,
            &idx_s,
            &ParaSelector::Index(0),
            "Journal of Examples",
            "New Journal",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_st.replacements, 1);
        assert!(u_s_tracked.contains(&format!(
            "<w:r>{italic_rpr}<w:delText>Journal of Examples</w:delText></w:r></w:del>"
        )));
        assert!(u_s_tracked.contains(&format!(
            "<w:r>{italic_rpr}<w:t>New Journal</w:t></w:r></w:ins>"
        )));
        let idx_st = DocumentIndex::parse(&u_s_tracked).unwrap();
        assert_eq!(
            idx_st.paragraphs[0].final_text,
            "Lead prefix New Journal suffix"
        );

        // 2. Multi-match replace_all inside an existing <w:ins> with prefix, suffix, and mixed rPr.
        let doc_multi_ins = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
                r#"<w:r>{lead_rpr}<w:t xml:space="preserve">Lead </w:t></w:r>"#,
                r#"<w:ins w:id="5" w:author="AuthorA" w:date="2026-11-01T00:00:00Z">"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">pre foo mid </w:t></w:r>"#,
                r#"<w:r>{bold_rpr}<w:t>foo post</w:t></w:r>"#,
                r#"</w:ins>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            lead_rpr = lead_rpr,
            italic_rpr = italic_rpr,
            bold_rpr = bold_rpr,
        );
        let idx_mi = DocumentIndex::parse(&doc_multi_ins).unwrap();

        let (u_mi_tracked, rep_mit) = edit_replace_text(
            &doc_multi_ins,
            &idx_mi,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts_tracked,
        )
        .unwrap();
        assert_eq!(rep_mit.replacements, 2);
        assert!(u_mi_tracked.contains(&format!("<w:r>{italic_rpr}<w:t>bar</w:t></w:r></w:ins>")));
        assert!(u_mi_tracked.contains(&format!("<w:r>{bold_rpr}<w:t>bar</w:t></w:r></w:ins>")));
        let idx_mit = DocumentIndex::parse(&u_mi_tracked).unwrap();
        assert_eq!(
            idx_mit.paragraphs[0].final_text,
            "Lead pre bar mid bar post"
        );
        let (acc_mi, _) = crate::accept::accept_all_revisions(&u_mi_tracked, &idx_mit).unwrap();
        assert_eq!(
            DocumentIndex::parse(&acc_mi).unwrap().paragraphs[0].final_text,
            "Lead pre bar mid bar post"
        );

        let (u_mi_untracked, rep_miu) = edit_replace_text(
            &doc_multi_ins,
            &idx_mi,
            &ParaSelector::Index(0),
            "foo",
            "bar",
            true,
            &opts_untracked,
        )
        .unwrap();
        assert_eq!(rep_miu.replacements, 2);
        assert!(u_mi_untracked.contains(&format!("<w:r>{italic_rpr}<w:t>bar</w:t></w:r>")));
        assert!(u_mi_untracked.contains(&format!("<w:r>{bold_rpr}<w:t>bar</w:t></w:r>")));
        assert_eq!(
            DocumentIndex::parse(&u_mi_untracked).unwrap().paragraphs[0].final_text,
            "Lead pre bar mid bar post"
        );

        // Untracked multi-match with math inside <w:ins> splits <w:ins> so <m:oMath> stays outside.
        let opts_markup_untracked = EditOptions {
            mode: RichMode::Markup,
            ..opts_untracked
        };
        let (u_mi_math, rep_mim) = edit_replace_text(
            &doc_multi_ins,
            &idx_mi,
            &ParaSelector::Index(0),
            "foo",
            "val $x$",
            true,
            &opts_markup_untracked,
        )
        .unwrap();
        assert_eq!(rep_mim.replacements, 2);
        assert!(u_mi_math.contains(&format!(
            r#"<w:r>{italic_rpr}<w:t xml:space="preserve">val </w:t></w:r>"#
        )));
        assert!(u_mi_math.contains(&format!(
            r#"<w:r>{bold_rpr}<w:t xml:space="preserve">val </w:t></w:r>"#
        )));
        let idx_mim = DocumentIndex::parse(&u_mi_math).unwrap();
        assert_eq!(idx_mim.math_spans.len(), 2);
        assert!(idx_mim.math_spans.iter().all(|m| !m.wrapped_in_revision));

        // 3. Word-diff replacement across italic run followed by plain run must not leak italic onto plain run.
        let doc_mixed = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r>{italic_rpr}<w:t xml:space="preserve">Journal </w:t></w:r>"#,
                r#"<w:r><w:t>old</w:t></w:r>"#,
                r#"</w:p></w:body></w:document>"#,
            ),
            italic_rpr = italic_rpr,
        );
        let idx_mix = DocumentIndex::parse(&doc_mixed).unwrap();
        let (u_mix, _) = edit_replace_text(
            &doc_mixed,
            &idx_mix,
            &ParaSelector::Index(0),
            "Journal old",
            "Journal new",
            false,
            &opts_tracked,
        )
        .unwrap();
        assert!(u_mix.contains("<w:r><w:t>new</w:t></w:r></w:ins>"));
        assert!(!u_mix.contains(&format!("<w:r>{italic_rpr}<w:t>new</w:t></w:r>")));
    }

    #[test]
    fn insert_paragraph_strips_heading_layout_props_by_default_and_respects_preserve_flag() {
        assert!(!EditOptions::default().preserve_heading_props);

        // 1. Heading with pStyle + keepNext + outlineLvl + spacing/ind/jc.
        let heading_ppr = concat!(
            r#"<w:pPr>"#,
            r#"<w:pStyle w:val="Heading1"/>"#,
            r#"<w:keepNext/>"#,
            r#"<w:spacing w:before="240" w:after="120"/>"#,
            r#"<w:ind w:firstLine="480"/>"#,
            r#"<w:jc w:val="left"/>"#,
            r#"<w:outlineLvl w:val="1"/>"#,
            r#"</w:pPr>"#,
        );
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p>{heading_ppr}<w:r><w:t>Section One</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            heading_ppr = heading_ppr,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();

        // Default (preserve_heading_props = false, untracked): strips heading pStyle,
        // keepNext & outlineLvl, keeps spacing/ind/jc and leaves anchor heading untouched.
        let opts_default = EditOptions::default();
        let (u_default, rep_def) = edit_insert_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Body paragraph.",
            &opts_default,
        )
        .unwrap();
        assert_eq!(rep_def.action, "insert_after");
        wordx_span::verify_well_formed_xml(&u_default).unwrap();
        let idx_def = DocumentIndex::parse(&u_default).unwrap();
        assert_eq!(idx_def.paragraphs.len(), 2);
        assert_eq!(idx_def.paragraphs[1].final_text, "Body paragraph.");
        let anchor_xml = idx_def.paragraphs[0].span.slice(&u_default);
        let inserted_xml = idx_def.paragraphs[1].span.slice(&u_default);
        assert!(anchor_xml.contains(r#"<w:pStyle w:val="Heading1"/>"#));
        assert!(anchor_xml.contains("<w:keepNext/>"));
        assert!(anchor_xml.contains(r#"<w:outlineLvl w:val="1"/>"#));
        assert!(!inserted_xml.contains("w:keepNext"));
        assert!(!inserted_xml.contains("w:outlineLvl"));
        assert!(!inserted_xml.contains("w:pStyle"));
        assert!(idx_def.paragraphs[1].style.is_none());
        assert!(inserted_xml.contains(r#"<w:spacing w:before="240" w:after="120"/>"#));
        assert!(inserted_xml.contains(r#"<w:ind w:firstLine="480"/>"#));
        assert!(inserted_xml.contains(r#"<w:jc w:val="left"/>"#));

        // Tracked mode (preserve_heading_props = false, track_changes = true): strips heading
        // props & heading pStyle cleanly before injecting <w:rPr><w:ins .../></w:rPr>.
        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-03T00:00:00Z".to_string()),
            ..EditOptions::default()
        };
        let (u_tracked, _) = edit_insert_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Tracked body paragraph.",
            &opts_tracked,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_tracked).unwrap();
        let idx_tr = DocumentIndex::parse(&u_tracked).unwrap();
        assert_eq!(idx_tr.paragraphs.len(), 2);
        assert_eq!(idx_tr.paragraphs[1].final_text, "Tracked body paragraph.");
        let inserted_tr = idx_tr.paragraphs[1].span.slice(&u_tracked);
        assert!(!inserted_tr.contains("w:keepNext"));
        assert!(!inserted_tr.contains("w:outlineLvl"));
        assert!(!inserted_tr.contains("w:pStyle"));
        assert!(idx_tr.paragraphs[1].style.is_none());
        assert!(inserted_tr.contains("<w:rPr><w:ins "));
        let (accepted, _) = crate::accept::accept_all_revisions(&u_tracked, &idx_tr).unwrap();
        assert_eq!(
            DocumentIndex::parse(&accepted).unwrap().paragraphs[1].final_text,
            "Tracked body paragraph."
        );

        // Opt-in preserve_heading_props = true retains <w:pStyle>, <w:keepNext/>, and <w:outlineLvl/>.
        let opts_preserve = EditOptions {
            preserve_heading_props: true,
            ..EditOptions::default()
        };
        let (u_keep, _) = edit_insert_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Subheading",
            &opts_preserve,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_keep).unwrap();
        let idx_keep = DocumentIndex::parse(&u_keep).unwrap();
        let inserted_keep = idx_keep.paragraphs[1].span.slice(&u_keep);
        assert!(inserted_keep.contains(r#"<w:pStyle w:val="Heading1"/>"#));
        assert!(inserted_keep.contains("<w:keepNext/>"));
        assert!(inserted_keep.contains(r#"<w:outlineLvl w:val="1"/>"#));
    }

    #[test]
    fn insert_paragraph_collapses_empty_ppr_after_stripping_heading_props_including_open_close() {
        // Heading whose <w:pPr> has only open/close heading layout flags.
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:keepNext w:val="1"></w:keepNext><w:outlineLvl w:val="1"></w:outlineLvl></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let (u_untracked, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Plain body.",
            &EditOptions::default(),
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_untracked).unwrap();
        let idx_u = DocumentIndex::parse(&u_untracked).unwrap();
        let ins_u = idx_u.paragraphs[1].span.slice(&u_untracked);
        assert!(!ins_u.contains("<w:pPr"));
        assert!(!ins_u.contains("w:keepNext"));
        assert!(!ins_u.contains("w:outlineLvl"));
        assert!(ins_u.starts_with("<w:p><w:r>"));

        let opts_tracked = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-12-03T00:00:00Z".to_string()),
            ..EditOptions::default()
        };
        let (u_tracked, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Index(0),
            false,
            "Tracked plain body.",
            &opts_tracked,
        )
        .unwrap();
        wordx_span::verify_well_formed_xml(&u_tracked).unwrap();
        let idx_t = DocumentIndex::parse(&u_tracked).unwrap();
        let ins_t = idx_t.paragraphs[1].span.slice(&u_tracked);
        assert!(!ins_t.contains("w:keepNext"));
        assert!(!ins_t.contains("w:outlineLvl"));
        assert!(ins_t.starts_with("<w:p><w:pPr><w:rPr><w:ins "));

        // Direct checks on strip_heading_layout_props edge cases.
        assert_eq!(strip_heading_layout_props(""), "");
        assert_eq!(strip_heading_layout_props("<w:pPr/>"), "");
        assert_eq!(strip_heading_layout_props("<w:pPr></w:pPr>"), "");
        let spaced_ppr = r#"<w:pPr> <w:keepNext/> <w:outlineLvl w:val="1"/> </w:pPr>"#;
        assert_eq!(strip_heading_layout_props(spaced_ppr), "");
        let body_ppr = r#"<w:pPr><w:pStyle w:val="BodyText"/><w:ind w:firstLine="420"/></w:pPr>"#;
        assert_eq!(strip_heading_layout_props(body_ppr), body_ppr);
        let normal_ppr = r#"<w:pPr><w:pStyle w:val="Normal"/></w:pPr>"#;
        assert_eq!(strip_heading_layout_props(normal_ppr), normal_ppr);
    }

    #[test]
    fn insert_paragraph_after_heading_styles_clears_heading_level_by_default() {
        let styles_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let style_levels = crate::stats::parse_styles_heading_levels(styles_xml);
        let heading_level_of = |para_xml: &str, style: Option<&str>| -> Option<u8> {
            crate::stats::extract_inline_outline_lvl(para_xml).or_else(|| {
                style.and_then(|st| {
                    style_levels
                        .get(st)
                        .copied()
                        .or_else(|| crate::stats::infer_heading_level_from_name(st))
                })
            })
        };

        for style_id in ["1", "Heading1", "heading 2", "标题 1"] {
            let doc = format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="{style_id}"/></w:pPr><w:r><w:t>Heading Anchor</w:t></w:r></w:p>"#,
                    r#"</w:body></w:document>"#,
                ),
                style_id = style_id,
            );
            let idx = DocumentIndex::parse(&doc).unwrap();
            assert!(
                heading_level_of(
                    idx.paragraphs[0].span.slice(&doc),
                    idx.paragraphs[0].style.as_deref()
                )
                .is_some(),
                "expected anchor {style_id} to resolve as a heading"
            );

            let (u_default, _) = edit_insert_paragraph(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                false,
                "Body paragraph after heading.",
                &EditOptions::default(),
            )
            .unwrap();
            wordx_span::verify_well_formed_xml(&u_default).unwrap();
            let idx_def = DocumentIndex::parse(&u_default).unwrap();
            let ins_def = &idx_def.paragraphs[1];
            assert!(
                ins_def.style.is_none(),
                "expected default insert after {style_id} to clear style, got {:?}",
                ins_def.style
            );
            assert_eq!(
                heading_level_of(ins_def.span.slice(&u_default), ins_def.style.as_deref()),
                None,
                "expected default insert after {style_id} to clear heading_level"
            );

            let (u_preserve, _) = edit_insert_paragraph(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                false,
                "Sibling heading.",
                &EditOptions {
                    preserve_heading_props: true,
                    ..EditOptions::default()
                },
            )
            .unwrap();
            wordx_span::verify_well_formed_xml(&u_preserve).unwrap();
            let idx_keep = DocumentIndex::parse(&u_preserve).unwrap();
            let ins_keep = &idx_keep.paragraphs[1];
            assert_eq!(ins_keep.style.as_deref(), Some(style_id));
            assert!(
                heading_level_of(ins_keep.span.slice(&u_preserve), ins_keep.style.as_deref())
                    .is_some(),
                "expected preserve_heading_props=true after {style_id} to keep heading_level"
            );
        }
    }
}
