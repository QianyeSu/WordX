use wordx_omml::{compile_latex_to_omml, lint_omml};
use wordx_span::{RunBuilder, RunStyle};

use crate::{ReviewError, TrackChangeBuilder};

/// Controls whether inline text interprets markdown/math (`**b**`, `*i*`, `^s^`, `$latex$`)
/// or writes literal plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichMode {
    Plain,
    Markup,
}

#[derive(Debug, Clone)]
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

/// Compiles inline text into WordprocessingML `<w:r>` + `<m:oMath>` nodes.
/// When `track` is `Some`, non-math runs are wrapped in `<w:ins ...>` while
/// `<m:oMath>` nodes are emitted outside `<w:ins>` as direct `<w:p>` siblings.
#[allow(dead_code)]
pub(crate) fn is_plain_text_for_mode(text: &str, mode: RichMode) -> bool {
    if mode == RichMode::Plain {
        return true;
    }
    match parse_inline_markup(text) {
        Ok(pieces) if pieces.is_empty() => true,
        Ok(pieces) if pieces.len() == 1 => matches!(
            &pieces[0],
            InlinePiece::Run {
                text: parsed,
                bold: false,
                italic: false,
                sup: false,
                sub: false,
            } if parsed == text
        ),
        _ => false,
    }
}

pub(crate) fn compile_omml_piece(latex: &str, display: bool) -> Result<String, ReviewError> {
    let kind = if display { "display" } else { "inline" };
    let omml = compile_latex_to_omml(latex, display)
        .map_err(|e| ReviewError::Edit(format!("invalid {kind} math '{latex}': {e}")))?;
    let issues = lint_omml(&omml);
    if !issues.is_empty() {
        return Err(ReviewError::Edit(format!(
            "{kind} math '{latex}' failed OMML lint: {}",
            issues[0].message
        )));
    }
    Ok(omml)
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

pub(crate) fn parse_inline_markup(input: &str) -> Result<Vec<InlinePiece>, ReviewError> {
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

    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && matches!(chars[i + 1], '$' | '*' | '^' | '~' | '\\')
        {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '$' {
            if let Some(end_rel) = find_closing_double(&chars[i + 2..], '$') {
                flush_plain(&mut plain, &mut pieces);
                let latex: String = chars[i + 2..i + 2 + end_rel].iter().collect();
                pieces.push(InlinePiece::DisplayMath(latex));
                i = i + 2 + end_rel + 2;
                continue;
            }
        }
        if c == '$' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '$') {
                flush_plain(&mut plain, &mut pieces);
                let latex: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                pieces.push(InlinePiece::Math(latex));
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if let Some(end_rel) = find_closing_double(&chars[i + 2..], '*') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 2..i + 2 + end_rel].iter().collect();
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
        }
        if c == '*' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '*') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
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
        }
        if c == '^' {
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '^') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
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
            if i + 1 < chars.len() && chars[i + 1] == '~' {
                plain.push_str("~~");
                i += 2;
                continue;
            }
            if let Some(end_rel) = find_closing_unescaped(&chars[i + 1..], '~') {
                flush_plain(&mut plain, &mut pieces);
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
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
    Ok(pieces)
}

fn find_closing_unescaped(slice: &[char], delim: char) -> Option<usize> {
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

fn find_closing_double(slice: &[char], delim: char) -> Option<usize> {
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
        assert!(!is_plain_text_for_mode("CO~2~", RichMode::Markup));
        assert!(is_plain_text_for_mode("~~approx~~", RichMode::Markup));
    }
}
