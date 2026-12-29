use serde::{Deserialize, Serialize};
use wordx_omml::{
    compile_latex_to_omml, extract_readable_math, lint_omml, strip_outer_math_delimiters,
};
use wordx_span::{
    DocumentIndex, MathSpan, OMML_NS_URI, PatchSet, RunBuilder, RunStyle, ensure_part_xmlns,
    escape_xml_text, space_preserve_attr, verify_well_formed_xml,
};

use crate::time_util::utc_now_iso8601;
use crate::{ReviewError, TrackChangeBuilder};

/// Controls whether inline text interprets markdown/math (`**b**`, `*i*`, `^s^`, `$latex$`)
/// or writes literal plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichMode {
    Plain,
    Markup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InlinePiece {
    Run {
        text: String,
        bold: bool,
        italic: bool,
        sup: bool,
        sub: bool,
    },
    Math(String),
    DisplayMath(String),
}

/// Controls edge-case behavior of [`parse_inline_markup_with_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InlineMarkupConfig {
    /// When true, empty spans (`$$$$`, `$$`, `****`, `**`, `^^`, `~~`) are rejected and
    /// unmatched `$$` / `**` pairs are emitted verbatim instead of falling through.
    pub(crate) reject_empty_spans: bool,
    /// When true, backslash-escaped delimiters inside formatted spans are unescaped.
    pub(crate) unescape_inner: bool,
    /// When true, doubled `^^` and `~~` delimiters are emitted as literal text.
    pub(crate) literal_double_sup_sub: bool,
}

impl InlineMarkupConfig {
    /// Standard rich-markup parsing used by `compile_inline_xml` and `edit`.
    pub(crate) const RICH: Self = Self {
        reject_empty_spans: true,
        unescape_inner: true,
        literal_double_sup_sub: true,
    };

    /// Legacy template-value rich-markup parsing used by `template`.
    pub(crate) const TEMPLATE: Self = Self {
        reject_empty_spans: false,
        unescape_inner: false,
        literal_double_sup_sub: false,
    };
}

pub(crate) fn compile_omml_piece(latex: &str, display: bool) -> Result<String, ReviewError> {
    let kind = if display { "display" } else { "inline" };
    let omml = compile_latex_to_omml(latex, display)
        .map_err(|e| ReviewError::Edit(format!("invalid {kind} math '{latex}': {e}")))?;
    verify_well_formed_xml(&omml)?;
    if let Some(issue) = lint_omml(&omml)
        .into_iter()
        .find(|i| i.code == "OMML002" || i.code == "OMML003")
    {
        return Err(ReviewError::Edit(format!(
            "{kind} math '{latex}' failed OMML lint ({}): {}",
            issue.code, issue.message
        )));
    }
    Ok(omml)
}

/// Summary entry for an `<m:oMath>` or `<m:oMathPara>` element in `word/document.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MathEntry {
    pub index: usize,
    pub para_idx: Option<usize>,
    pub is_display: bool,
    pub readable: String,
    pub xml_len: usize,
    pub wrapped_in_revision: bool,
}

/// Selector targeting a single OMML math element for replace/delete operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MathSelector {
    Index(usize),
    ParaNth {
        para_idx: usize,
        nth: usize,
    },
    Find {
        expr: String,
        para_idx: Option<usize>,
    },
}

/// Report returned by [`replace_math_span`] and [`delete_math_span`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MathEditReport {
    pub action: String,
    pub index: usize,
    pub para_idx: Option<usize>,
    pub is_display: bool,
    pub track_changes: bool,
    pub old_readable: String,
    pub new_readable: Option<String>,
}

/// Lists all top-level OMML math spans (`<m:oMathPara>` and standalone `<m:oMath>`)
/// in `word/document.xml`, skipping `<mc:Fallback>` duplicates.
pub fn list_math_spans(xml: &str) -> Result<Vec<MathEntry>, ReviewError> {
    let index = DocumentIndex::parse(xml)?;
    Ok(index
        .math_spans
        .iter()
        .map(|m| MathEntry {
            index: m.index,
            para_idx: m.para_idx,
            is_display: m.is_display,
            readable: extract_readable_math(m.span.slice(xml)),
            xml_len: m.span.len(),
            wrapped_in_revision: m.wrapped_in_revision,
        })
        .collect())
}

fn resolve_math_span<'a>(
    xml: &str,
    index: &'a DocumentIndex,
    selector: &MathSelector,
) -> Result<(&'a MathSpan, String), ReviewError> {
    match selector {
        MathSelector::Index(target_idx) => {
            let m = index
                .math_spans
                .iter()
                .find(|m| m.index == *target_idx)
                .ok_or_else(|| {
                    ReviewError::Edit(format!(
                        "math index {target_idx} out of range (document has {} math span(s))",
                        index.math_spans.len()
                    ))
                })?;
            let readable = extract_readable_math(m.span.slice(xml));
            Ok((m, readable))
        }
        MathSelector::ParaNth { para_idx, nth } => {
            let in_para: Vec<&MathSpan> = index
                .math_spans
                .iter()
                .filter(|m| m.para_idx == Some(*para_idx))
                .collect();
            let m = in_para.get(*nth).copied().ok_or_else(|| {
                ReviewError::Edit(format!(
                    "math span #{nth} not found in paragraph {para_idx} (paragraph has {} math span(s))",
                    in_para.len()
                ))
            })?;
            let readable = extract_readable_math(m.span.slice(xml));
            Ok((m, readable))
        }
        MathSelector::Find { expr, para_idx } => {
            let raw_q = expr.trim();
            if raw_q.is_empty() {
                return Err(ReviewError::Edit(
                    "math --find expression cannot be empty".to_string(),
                ));
            }
            let alt_q = strip_outer_math_delimiters(raw_q)
                .ok()
                .and_then(|(inner, delim)| delim.map(|_| inner.trim()))
                .filter(|s| !s.is_empty());

            let candidates: Vec<(&MathSpan, String)> = index
                .math_spans
                .iter()
                .filter(|m| para_idx.is_none_or(|p| m.para_idx == Some(p)))
                .map(|m| (m, extract_readable_math(m.span.slice(xml))))
                .collect();

            let exact: Vec<(&MathSpan, String)> = candidates
                .iter()
                .filter(|(_, r)| {
                    let rt = r.trim();
                    rt == raw_q || alt_q.is_some_and(|aq| rt == aq)
                })
                .cloned()
                .collect();

            if exact.len() == 1 {
                if let Some(hit) = exact.into_iter().next() {
                    return Ok(hit);
                }
                return Err(ReviewError::Edit(format!(
                    "no math span matching '{expr}' found"
                )));
            }
            if exact.len() > 1 {
                let ids: Vec<String> = exact.iter().map(|(m, _)| m.index.to_string()).collect();
                return Err(ReviewError::Edit(format!(
                    "ambiguous math --find '{expr}': matched {} exact math spans (indices: {}); disambiguate with --index or --para/--nth",
                    exact.len(),
                    ids.join(", ")
                )));
            }

            let partial: Vec<(&MathSpan, String)> = candidates
                .into_iter()
                .filter(|(_, r)| r.contains(raw_q) || alt_q.is_some_and(|aq| r.contains(aq)))
                .collect();

            if partial.len() == 1 {
                if let Some(hit) = partial.into_iter().next() {
                    return Ok(hit);
                }
                return Err(ReviewError::Edit(format!(
                    "no math span matching '{expr}' found"
                )));
            }
            if partial.len() > 1 {
                let ids: Vec<String> = partial.iter().map(|(m, _)| m.index.to_string()).collect();
                return Err(ReviewError::Edit(format!(
                    "ambiguous math --find '{expr}': matched {} math spans (indices: {}); disambiguate with --index or --para/--nth",
                    partial.len(),
                    ids.join(", ")
                )));
            }

            Err(ReviewError::Edit(format!(
                "no math span matching '{expr}' found"
            )))
        }
    }
}

fn build_deleted_math_run_xml(readable: &str) -> String {
    let rpr = RunBuilder::new(readable).build_rpr_xml();
    let space_attr = space_preserve_attr(readable);
    let escaped = escape_xml_text(readable);
    format!("<w:r>{rpr}<w:delText{space_attr}>{escaped}</w:delText></w:r>")
}

/// Surgically replaces a targeted OMML math element with compiled `new_latex`.
///
/// Strips balanced outer `$...$` / `$$...$$` delimiters, inherits the target's
/// display mode unless overridden, validates well-formedness + `OMML002`/`OMML003`,
/// ensures `xmlns:m` on the root element, and under `track = true` obeys `W007` by
/// emitting `<w:del><w:r><w:delText>{old_readable}</w:delText></w:r></w:del>`
/// followed by a bare sibling `<m:oMath>` / `<m:oMathPara>`.
pub fn replace_math_span(
    xml: &str,
    selector: &MathSelector,
    new_latex: &str,
    display_override: Option<bool>,
    track: bool,
    author: &str,
) -> Result<(String, MathEditReport), ReviewError> {
    let index = DocumentIndex::parse(xml)?;
    let (target, old_readable) = resolve_math_span(xml, &index, selector)?;
    if track && target.wrapped_in_revision {
        return Err(ReviewError::IllegalMathInRevision);
    }

    let (stripped_latex, delim_display) = strip_outer_math_delimiters(new_latex)
        .map_err(|e| ReviewError::Edit(format!("invalid math '{new_latex}': {e}")))?;
    let target_display = display_override
        .or(delim_display)
        .unwrap_or(target.is_display);
    let new_omml = compile_omml_piece(stripped_latex, target_display)?;
    let new_readable = extract_readable_math(&new_omml);

    let replacement = if track {
        let mut tb =
            TrackChangeBuilder::new(author, utc_now_iso8601(), index.revision_stats.max_id);
        let del_run = build_deleted_math_run_xml(&old_readable);
        let del_xml = tb.wrap_deletion(&del_run)?;
        format!("{del_xml}{new_omml}")
    } else {
        new_omml
    };

    let mut patches = PatchSet::new();
    patches.replace(target.span, replacement);
    let patched = patches.apply(xml)?;
    let updated = ensure_part_xmlns(&patched, "xmlns:m", OMML_NS_URI)?;

    Ok((
        updated,
        MathEditReport {
            action: "math_replace".to_string(),
            index: target.index,
            para_idx: target.para_idx,
            is_display: target_display,
            track_changes: track,
            old_readable,
            new_readable: Some(new_readable),
        },
    ))
}

/// Surgically deletes a targeted OMML math element.
///
/// Under `track = true`, obeys `W007` by replacing the OMML element with
/// `<w:del><w:r><w:delText>{old_readable}</w:delText></w:r></w:del>` rather
/// than wrapping `<m:oMath>` inside `<w:del>`.
pub fn delete_math_span(
    xml: &str,
    selector: &MathSelector,
    track: bool,
    author: &str,
) -> Result<(String, MathEditReport), ReviewError> {
    let index = DocumentIndex::parse(xml)?;
    let (target, old_readable) = resolve_math_span(xml, &index, selector)?;
    if track && target.wrapped_in_revision {
        return Err(ReviewError::IllegalMathInRevision);
    }

    let mut patches = PatchSet::new();
    if track {
        let mut tb =
            TrackChangeBuilder::new(author, utc_now_iso8601(), index.revision_stats.max_id);
        let del_run = build_deleted_math_run_xml(&old_readable);
        let del_xml = tb.wrap_deletion(&del_run)?;
        patches.replace(target.span, del_xml);
    } else {
        patches.delete(target.span);
    }
    let updated = patches.apply(xml)?;

    Ok((
        updated,
        MathEditReport {
            action: "math_delete".to_string(),
            index: target.index,
            para_idx: target.para_idx,
            is_display: target.is_display,
            track_changes: track,
            old_readable,
            new_readable: None,
        },
    ))
}

pub fn compile_inline_xml(
    text: &str,
    style: &RunStyle,
    mode: RichMode,
    mut track: Option<&mut TrackChangeBuilder>,
) -> Result<String, ReviewError> {
    if mode == RichMode::Plain {
        let run_xml = RunBuilder::from_style(text, style).build_xml();
        return match track {
            Some(tb) => tb.wrap_insertion(&run_xml),
            None => Ok(run_xml),
        };
    }

    let pieces = parse_inline_markup(text)?;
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
                bold,
                italic,
                sup,
                sub,
            } => {
                if text.is_empty() {
                    continue;
                }
                let rb = RunBuilder::from_style(text, style)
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

fn unescape_inline_text(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\'
            && i + 1 < chars.len()
            && matches!(chars[i + 1], '$' | '*' | '^' | '~' | '\\')
        {
            out.push(chars[i + 1]);
            i += 2;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

pub(crate) fn parse_inline_markup(input: &str) -> Result<Vec<InlinePiece>, ReviewError> {
    Ok(parse_inline_markup_with_config(
        input,
        InlineMarkupConfig::RICH,
    ))
}

pub(crate) fn parse_inline_markup_with_config(
    input: &str,
    config: InlineMarkupConfig,
) -> Vec<InlinePiece> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    let flush_plain = |plain: &mut String, pieces: &mut Vec<InlinePiece>| {
        if !plain.is_empty() {
            pieces.push(InlinePiece::Run {
                text: std::mem::take(plain),
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            });
        }
    };
    let accept_span = |n: usize| !config.reject_empty_spans || n > 0;
    let extract_inner = |slice: &[char]| -> String {
        if config.unescape_inner {
            unescape_inline_text(slice)
        } else {
            slice.iter().collect()
        }
    };

    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && matches!(chars[i + 1], '$' | '*' | '^' | '~' | '\\')
        {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '$' {
            if let Some(end_rel) =
                find_closing_double(&chars[i + 2..], '$').filter(|&n| accept_span(n))
            {
                flush_plain(&mut plain, &mut pieces);
                let latex: String = chars[i + 2..i + 2 + end_rel].iter().collect();
                pieces.push(InlinePiece::DisplayMath(latex));
                i = i + 2 + end_rel + 2;
                continue;
            }
            if config.reject_empty_spans {
                plain.push_str("$$");
                i += 2;
                continue;
            }
        }
        if c == '$'
            && let Some(end_rel) =
                find_closing_unescaped(&chars[i + 1..], '$').filter(|&n| accept_span(n))
        {
            flush_plain(&mut plain, &mut pieces);
            let latex: String = chars[i + 1..i + 1 + end_rel].iter().collect();
            pieces.push(InlinePiece::Math(latex));
            i = i + 1 + end_rel + 1;
            continue;
        }
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if let Some(end_rel) =
                find_closing_double(&chars[i + 2..], '*').filter(|&n| accept_span(n))
            {
                flush_plain(&mut plain, &mut pieces);
                let inner = extract_inner(&chars[i + 2..i + 2 + end_rel]);
                pieces.push(InlinePiece::Run {
                    text: inner,
                    bold: true,
                    italic: false,
                    sup: false,
                    sub: false,
                });
                i = i + 2 + end_rel + 2;
                continue;
            }
            if config.reject_empty_spans {
                plain.push_str("**");
                i += 2;
                continue;
            }
        }
        if c == '*'
            && let Some(end_rel) =
                find_closing_unescaped(&chars[i + 1..], '*').filter(|&n| accept_span(n))
        {
            flush_plain(&mut plain, &mut pieces);
            let inner = extract_inner(&chars[i + 1..i + 1 + end_rel]);
            pieces.push(InlinePiece::Run {
                text: inner,
                bold: false,
                italic: true,
                sup: false,
                sub: false,
            });
            i = i + 1 + end_rel + 1;
            continue;
        }
        if c == '^' {
            if config.literal_double_sup_sub && i + 1 < chars.len() && chars[i + 1] == '^' {
                plain.push_str("^^");
                i += 2;
                continue;
            }
            if let Some(end_rel) =
                find_closing_unescaped(&chars[i + 1..], '^').filter(|&n| accept_span(n))
            {
                flush_plain(&mut plain, &mut pieces);
                let inner = extract_inner(&chars[i + 1..i + 1 + end_rel]);
                pieces.push(InlinePiece::Run {
                    text: inner,
                    bold: false,
                    italic: false,
                    sup: true,
                    sub: false,
                });
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        if c == '~' {
            if config.literal_double_sup_sub && i + 1 < chars.len() && chars[i + 1] == '~' {
                plain.push_str("~~");
                i += 2;
                continue;
            }
            if let Some(end_rel) =
                find_closing_unescaped(&chars[i + 1..], '~').filter(|&n| accept_span(n))
            {
                flush_plain(&mut plain, &mut pieces);
                let inner = extract_inner(&chars[i + 1..i + 1 + end_rel]);
                pieces.push(InlinePiece::Run {
                    text: inner,
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: true,
                });
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        plain.push(c);
        i += 1;
    }

    flush_plain(&mut plain, &mut pieces);
    pieces
}

pub(crate) fn find_closing_unescaped(slice: &[char], delim: char) -> Option<usize> {
    let mut i = 0;
    while i < slice.len() {
        if slice[i] == '\\' && i + 1 < slice.len() {
            i += 2;
            continue;
        }
        if slice[i] == delim {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(crate) fn find_closing_double(slice: &[char], delim: char) -> Option<usize> {
    let mut i = 0;
    while i + 1 < slice.len() {
        if slice[i] == '\\' {
            i += 2;
            continue;
        }
        if slice[i] == delim && slice[i + 1] == delim {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_display_math_outside_track_ins() {
        let mut tb = TrackChangeBuilder::new("Tester", "2026-11-30T00:00:00Z", 1);
        let xml = compile_inline_xml(
            r"Eq: $$\frac{a}{b} #(1)$$",
            &RunStyle::default(),
            RichMode::Markup,
            Some(&mut tb),
        )
        .unwrap();
        assert!(xml.contains("<w:ins "));
        assert!(xml.contains("<m:oMathPara>"));
        assert!(xml.contains("<m:eqArr>"));
        // <m:oMathPara> must sit outside <w:ins>...</w:ins>
        let ins_end = xml.find("</w:ins>").unwrap();
        let math_start = xml.find("<m:oMathPara>").unwrap();
        assert!(math_start > ins_end);
    }

    #[test]
    fn parses_and_compiles_subscript_ignoring_double_tilde_and_escapes() {
        let mut tb = TrackChangeBuilder::new("Tester", "2026-12-01T00:00:00Z", 1);
        let xml = compile_inline_xml(
            r"CO~2~, PM~2.5~, X~1.5-2.0~, ~~literal~~ and \~tilde",
            &RunStyle::default(),
            RichMode::Markup,
            Some(&mut tb),
        )
        .unwrap();
        assert_eq!(
            xml.matches(r#"<w:vertAlign w:val="subscript"/>"#).count(),
            3
        );
        assert!(xml.contains("<w:t>2</w:t>"));
        assert!(xml.contains("<w:t>2.5</w:t>"));
        assert!(xml.contains("<w:t>1.5-2.0</w:t>"));
        assert!(xml.contains("~~literal~~"));
        assert!(xml.contains("~tilde"));
    }

    #[test]
    fn compile_omml_piece_allows_linear_slash_units_while_enforcing_omml002_omml003() {
        let unit_xml = compile_omml_piece(r"W/m^2", false).unwrap();
        assert!(unit_xml.contains("<m:oMath>"));
        assert_eq!(extract_readable_math(&unit_xml), "W/m^2");

        let prose_unit = compile_omml_piece(r"\mathrm{m/s}", false).unwrap();
        assert!(prose_unit.contains("<m:oMath>"));
        assert!(prose_unit.contains("<m:t>m/s</m:t>"));

        let inline_compiled =
            compile_inline_xml("Flux $W/m^2$", &RunStyle::default(), RichMode::Markup, None)
                .unwrap();
        assert!(inline_compiled.contains("W/</m:t>"));
    }

    #[test]
    fn list_replace_and_delete_math_spans_with_w007_track_safety_and_xmlns_m() {
        // Root <w:document> deliberately omits `xmlns:m` to verify `xmlns:m` injection on replace.
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Value </w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"<w:p><m:oMathPara><m:oMath><m:r><m:t>y</m:t></m:r><m:r><m:t>=</m:t></m:r><m:r><m:t>1</m:t></m:r></m:oMath></m:oMathPara><m:oMath><m:r><m:t>z</m:t></m:r></m:oMath></w:p>"#,
            r#"<w:p><w:ins w:id="5" w:author="Old" w:date="2026-12-01T00:00:00Z"><m:oMath><m:r><m:t>w</m:t></m:r></m:oMath></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let entries = list_math_spans(doc).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].para_idx, Some(0));
        assert!(!entries[0].is_display);
        assert_eq!(entries[0].readable, "x");
        assert_eq!(entries[1].para_idx, Some(1));
        assert!(entries[1].is_display);
        assert_eq!(entries[2].para_idx, Some(1));
        assert!(!entries[2].is_display);
        assert_eq!(entries[2].readable, "z");
        assert!(entries[3].wrapped_in_revision);

        // Untracked replace via ParaNth with outer `$...$` and linear `/` unit, injecting `xmlns:m`.
        let (rep_xml, rep_info) = replace_math_span(
            doc,
            &MathSelector::ParaNth {
                para_idx: 1,
                nth: 1,
            },
            "$W/m^2$",
            None,
            false,
            "Tester",
        )
        .unwrap();
        assert_eq!(rep_info.action, "math_replace");
        assert_eq!(rep_info.index, 2);
        assert_eq!(rep_info.old_readable, "z");
        assert!(!rep_info.is_display);
        assert!(
            rep_info
                .new_readable
                .as_deref()
                .is_some_and(|s| s.contains("W/m^2"))
        );
        assert!(
            rep_xml.contains(
                r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#
            )
        );
        verify_well_formed_xml(&rep_xml).unwrap();

        // Tracked replace via Find: allocates w:id = max_id + 1 (6), emits <w:del><w:r><w:delText>...</w:delText></w:r></w:del> + bare <m:oMath>, obeying W007!
        let (trk_rep_xml, trk_rep_info) = replace_math_span(
            doc,
            &MathSelector::Find {
                expr: "x".to_string(),
                para_idx: Some(0),
            },
            r"$$E = mc^2$$",
            None,
            true,
            "Reviewer",
        )
        .unwrap();
        assert!(trk_rep_info.track_changes);
        assert!(trk_rep_info.is_display);
        assert!(trk_rep_xml.contains(r#"<w:del w:id="6" w:author="Reviewer""#));
        assert!(trk_rep_xml.contains("<w:delText>x</w:delText>"));
        let del_end = trk_rep_xml.find("</w:del>").unwrap();
        let new_math_pos = trk_rep_xml.find("<m:oMathPara>").unwrap();
        assert!(new_math_pos > del_end);
        let trk_rep_entries = list_math_spans(&trk_rep_xml).unwrap();
        assert!(!trk_rep_entries[0].wrapped_in_revision);

        // Tracked delete via Index: obeys W007 (never wraps <m:oMath> in <w:del>).
        let (trk_del_xml, trk_del_info) =
            delete_math_span(doc, &MathSelector::Index(0), true, "Reviewer").unwrap();
        assert_eq!(trk_del_info.action, "math_delete");
        assert_eq!(trk_del_info.old_readable, "x");
        assert!(trk_del_info.new_readable.is_none());
        assert!(trk_del_xml.contains(r#"<w:del w:id="6" w:author="Reviewer""#));
        assert!(trk_del_xml.contains("<w:delText>x</w:delText>"));
        assert_eq!(list_math_spans(&trk_del_xml).unwrap().len(), 3);

        // Untracked delete via Index removes the math span cleanly.
        let (untrk_del_xml, untrk_del_info) =
            delete_math_span(doc, &MathSelector::Index(0), false, "Reviewer").unwrap();
        assert!(!untrk_del_info.track_changes);
        assert_eq!(list_math_spans(&untrk_del_xml).unwrap().len(), 3);
        assert!(!untrk_del_xml.contains("<w:del"));

        // Refuses tracked edit on math already wrapped inside <w:ins>/<w:del> (W007 guard).
        assert!(matches!(
            delete_math_span(doc, &MathSelector::Index(3), true, "Reviewer"),
            Err(ReviewError::IllegalMathInRevision)
        ));
    }

    #[test]
    fn parse_inline_markup_config_empty_spans_behavior() {
        let plain_run = |s: &str| InlinePiece::Run {
            text: s.to_string(),
            bold: false,
            italic: false,
            sup: false,
            sub: false,
        };

        // RICH mode rejects empty spans and preserves unmatched doubled delimiters verbatim.
        assert_eq!(
            parse_inline_markup_with_config("$$$$", InlineMarkupConfig::RICH),
            vec![plain_run("$$$$")]
        );
        assert_eq!(
            parse_inline_markup_with_config("$$", InlineMarkupConfig::RICH),
            vec![plain_run("$$")]
        );
        assert_eq!(
            parse_inline_markup_with_config("****", InlineMarkupConfig::RICH),
            vec![plain_run("****")]
        );
        assert_eq!(
            parse_inline_markup_with_config("**", InlineMarkupConfig::RICH),
            vec![plain_run("**")]
        );
        assert_eq!(
            parse_inline_markup_with_config("$$a$", InlineMarkupConfig::RICH),
            vec![plain_run("$$a$")]
        );
        assert_eq!(
            parse_inline_markup_with_config("**a*", InlineMarkupConfig::RICH),
            vec![plain_run("**a*")]
        );

        // TEMPLATE mode accepts empty spans and lets unmatched doubled delimiters fall through.
        assert_eq!(
            parse_inline_markup_with_config("$$$$", InlineMarkupConfig::TEMPLATE),
            vec![InlinePiece::DisplayMath(String::new())]
        );
        assert_eq!(
            parse_inline_markup_with_config("$$", InlineMarkupConfig::TEMPLATE),
            vec![InlinePiece::Math(String::new())]
        );
        assert_eq!(
            parse_inline_markup_with_config("****", InlineMarkupConfig::TEMPLATE),
            vec![InlinePiece::Run {
                text: String::new(),
                bold: true,
                italic: false,
                sup: false,
                sub: false,
            }]
        );
        assert_eq!(
            parse_inline_markup_with_config("**", InlineMarkupConfig::TEMPLATE),
            vec![InlinePiece::Run {
                text: String::new(),
                bold: false,
                italic: true,
                sup: false,
                sub: false,
            }]
        );
        assert_eq!(
            parse_inline_markup_with_config("$$a$", InlineMarkupConfig::TEMPLATE),
            vec![InlinePiece::Math(String::new()), plain_run("a$")]
        );
        assert_eq!(
            parse_inline_markup_with_config("**a*", InlineMarkupConfig::TEMPLATE),
            vec![
                InlinePiece::Run {
                    text: String::new(),
                    bold: false,
                    italic: true,
                    sup: false,
                    sub: false,
                },
                plain_run("a*"),
            ]
        );
    }

    #[test]
    fn parse_inline_markup_config_inner_backslash_escapes() {
        let input = r"**a\*b** *c\*d* ^e\^f^ ~g\~h~";

        // RICH mode unescapes backslash-escaped delimiters inside formatted spans.
        assert_eq!(
            parse_inline_markup_with_config(input, InlineMarkupConfig::RICH),
            vec![
                InlinePiece::Run {
                    text: "a*b".to_string(),
                    bold: true,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: "c*d".to_string(),
                    bold: false,
                    italic: true,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: "e^f".to_string(),
                    bold: false,
                    italic: false,
                    sup: true,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: "g~h".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: true,
                },
            ]
        );

        // TEMPLATE mode preserves raw backslashes inside formatted spans.
        assert_eq!(
            parse_inline_markup_with_config(input, InlineMarkupConfig::TEMPLATE),
            vec![
                InlinePiece::Run {
                    text: r"a\*b".to_string(),
                    bold: true,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: r"c\*d".to_string(),
                    bold: false,
                    italic: true,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: r"e\^f".to_string(),
                    bold: false,
                    italic: false,
                    sup: true,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: r"g\~h".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: true,
                },
            ]
        );
    }

    #[test]
    fn parse_inline_markup_config_doubled_sup_and_sub_delimiters() {
        let input = "^^up^^ and ~~down~~";

        // RICH mode treats doubled ^^ and ~~ as literal text.
        assert_eq!(
            parse_inline_markup_with_config(input, InlineMarkupConfig::RICH),
            vec![InlinePiece::Run {
                text: "^^up^^ and ~~down~~".to_string(),
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            }]
        );

        // TEMPLATE mode matches empty ^...^ and ~...~ spans on doubled delimiters.
        assert_eq!(
            parse_inline_markup_with_config(input, InlineMarkupConfig::TEMPLATE),
            vec![
                InlinePiece::Run {
                    text: String::new(),
                    bold: false,
                    italic: false,
                    sup: true,
                    sub: false,
                },
                InlinePiece::Run {
                    text: "up".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: String::new(),
                    bold: false,
                    italic: false,
                    sup: true,
                    sub: false,
                },
                InlinePiece::Run {
                    text: " and ".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: String::new(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: true,
                },
                InlinePiece::Run {
                    text: "down".to_string(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: false,
                },
                InlinePiece::Run {
                    text: String::new(),
                    bold: false,
                    italic: false,
                    sup: false,
                    sub: true,
                },
            ]
        );
    }
}
