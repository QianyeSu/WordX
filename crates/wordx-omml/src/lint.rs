use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, PatchSet, SpanError, escape_xml_attr};

use crate::OmmlError;

/// Issue detected inside an OMML math fragment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OmmlIssue {
    pub code: String,
    pub message: String,
    pub snippet: String,
}

/// Options for normalizing OMML math elements via `PatchSet`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MathFormatOptions {
    pub font: String,
    pub fix_minus: bool,
    pub normalize_sty: bool,
}

impl Default for MathFormatOptions {
    fn default() -> Self {
        Self {
            font: "Cambria Math".to_string(),
            fix_minus: false,
            normalize_sty: true,
        }
    }
}

/// Summary report emitted by `normalize_omml_xml` / `normalize_omml_xml_in_spans`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MathFormatReport {
    pub font: String,
    pub math_blocks_scanned: usize,
    pub runs_scanned: usize,
    pub fonts_updated: usize,
    pub fonts_inserted: usize,
    pub sty_normalized: usize,
    pub minus_fixed: usize,
    pub total_patches: usize,
    #[serde(default)]
    pub patched_paras: Vec<usize>,
}

fn attr_is_on(e: &BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        let k = a.key.as_ref();
        if k == "w:val" || k == "m:val" {
            let v = a.value.trim().to_ascii_lowercase();
            return !matches!(v.as_str(), "0" | "false" | "off");
        }
    }
    true
}

fn is_greek_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0370..=0x03FF | 0x1F00..=0x1FFF | 0x1D6A8..=0x1D7CB
    ) && c.is_alphabetic()
}

fn is_coordinate_pair_label(text: &str) -> bool {
    let Some((left, right)) = text.split_once('-') else {
        return false;
    };
    if right.contains('-') {
        return false;
    }
    let is_alpha_or_greek = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphabetic() || is_greek_char(c))
    };
    if !is_alpha_or_greek(left) || !is_alpha_or_greek(right) {
        return false;
    }
    let is_greek_or_multi = |s: &str| s.chars().any(is_greek_char) || s.chars().count() >= 2;
    is_greek_or_multi(left) || is_greek_or_multi(right)
}

fn has_disallowed_ascii_minus(text: &str) -> bool {
    text.contains('-') && !is_coordinate_pair_label(text)
}

fn collect_non_cambria_fonts(e: &BytesStart<'_>, skip_east_asia: bool) -> Vec<String> {
    let mut ascii_seen = false;
    let mut ascii_non_cambria = false;
    let mut hansi_seen = false;
    let mut hansi_non_cambria = false;
    let mut cs_tnr_idx: Option<usize> = None;
    let mut bad = Vec::new();

    for a in e.attributes().flatten() {
        let k = a.key.as_ref();
        let val = a.value.trim();
        if k == "w:ascii" {
            ascii_seen = true;
            if !val.is_empty() && !val.eq_ignore_ascii_case("Cambria Math") {
                ascii_non_cambria = true;
            }
        }
        if k == "w:hAnsi" {
            hansi_seen = true;
            if !val.is_empty() && !val.eq_ignore_ascii_case("Cambria Math") {
                hansi_non_cambria = true;
            }
        }
        if k == "w:asciiTheme" && !val.is_empty() && !val.eq_ignore_ascii_case("Cambria Math") {
            ascii_seen = true;
            ascii_non_cambria = true;
        }
        if k == "w:hAnsiTheme" && !val.is_empty() && !val.eq_ignore_ascii_case("Cambria Math") {
            hansi_seen = true;
            hansi_non_cambria = true;
        }
        let is_font_attr = matches!(
            k,
            "w:ascii" | "w:hAnsi" | "w:cs" | "w:asciiTheme" | "w:hAnsiTheme" | "w:csTheme"
        ) || (!skip_east_asia && matches!(k, "w:eastAsia" | "w:eastAsiaTheme"));
        if !is_font_attr {
            continue;
        }
        if !val.is_empty() && !val.eq_ignore_ascii_case("Cambria Math") {
            if k == "w:cs" && val.eq_ignore_ascii_case("Times New Roman") {
                cs_tnr_idx = Some(bad.len());
            }
            bad.push(format!("{k}=\"{val}\""));
        }
    }

    // Microsoft Word natively emits `w:cs="Times New Roman"` inside OMML runs
    // either alongside `w:ascii`/`w:hAnsi="Cambria Math"` or standalone when
    // `<m:mathFont m:val="Cambria Math"/>` is inherited.
    let ascii_ok = !ascii_seen || !ascii_non_cambria;
    let hansi_ok = !hansi_seen || !hansi_non_cambria;
    if let Some(idx) = cs_tnr_idx.filter(|_| ascii_ok && hansi_ok) {
        bad.remove(idx);
    }

    bad
}

#[derive(Clone, Copy, Default)]
struct FState {
    in_fpr: bool,
    is_lin: bool,
}

/// Checks an OMML XML fragment for slash-degraded fractions (`OMML001`),
/// non-`Cambria Math` fonts (`OMML002`), and ASCII `-` minus signs (`OMML003`).
pub fn lint_omml(omml_xml: &str) -> Vec<OmmlIssue> {
    let mut issues = Vec::new();
    let mut reader = Reader::from_str(omml_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth: usize = 0;
    let mut rpr_change_depth: usize = 0;
    let mut in_mr = false;
    let mut mr_is_nor = false;
    let mut in_ctrl_pr: usize = 0;
    let mut in_mt = false;
    let mut f_stack: Vec<FState> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:rPrChange" {
                    rpr_change_depth += 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "m:f" => {
                        f_stack.push(FState::default());
                    }
                    "m:fPr" => {
                        if let Some(f) = f_stack.last_mut() {
                            f.in_fpr = true;
                        }
                    }
                    "m:type" => {
                        if let Some(f) = f_stack.last_mut()
                            && f.in_fpr
                            && extract_m_val(e).as_deref().map(str::trim) == Some("lin")
                        {
                            f.is_lin = true;
                        }
                    }
                    "m:r" => {
                        in_mr = true;
                        mr_is_nor = false;
                        in_mt = false;
                    }
                    "m:nor" if in_mr => {
                        if attr_is_on(e) {
                            mr_is_nor = true;
                        }
                    }
                    "m:ctrlPr" => {
                        in_ctrl_pr += 1;
                    }
                    "w:rFonts" if in_mr || in_ctrl_pr > 0 => {
                        let bad = collect_non_cambria_fonts(e, in_mr && mr_is_nor);
                        if !bad.is_empty() {
                            issues.push(OmmlIssue {
                                code: "OMML002".to_string(),
                                message: format!(
                                    "non-Cambria Math font in OMML ({}); normalize with `wordx format math`",
                                    bad.join(", ")
                                ),
                                snippet: omml_xml[ev_start..ev_end].chars().take(120).collect(),
                            });
                        }
                    }
                    "m:t" => {
                        in_mt = true;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || rpr_change_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:rPrChange" {
                    continue;
                }
                match e.name().as_ref() {
                    "m:type" => {
                        if let Some(f) = f_stack.last_mut()
                            && f.in_fpr
                            && extract_m_val(e).as_deref().map(str::trim) == Some("lin")
                        {
                            f.is_lin = true;
                        }
                    }
                    "m:nor" if in_mr => {
                        if attr_is_on(e) {
                            mr_is_nor = true;
                        }
                    }
                    "w:rFonts" if in_mr || in_ctrl_pr > 0 => {
                        let bad = collect_non_cambria_fonts(e, in_mr && mr_is_nor);
                        if !bad.is_empty() {
                            issues.push(OmmlIssue {
                                code: "OMML002".to_string(),
                                message: format!(
                                    "non-Cambria Math font in OMML ({}); normalize with `wordx format math`",
                                    bad.join(", ")
                                ),
                                snippet: omml_xml[ev_start..ev_end].chars().take(120).collect(),
                            });
                        }
                    }
                    _ => {}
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
                if qn.as_ref() == "w:rPrChange" {
                    rpr_change_depth = rpr_change_depth.saturating_sub(1);
                    continue;
                }
                if rpr_change_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "m:fPr" => {
                        if let Some(f) = f_stack.last_mut() {
                            f.in_fpr = false;
                        }
                    }
                    "m:f" => {
                        f_stack.pop();
                    }
                    "m:r" => {
                        in_mr = false;
                        mr_is_nor = false;
                        in_mt = false;
                    }
                    "m:ctrlPr" => {
                        in_ctrl_pr = in_ctrl_pr.saturating_sub(1);
                    }
                    "m:t" => {
                        in_mt = false;
                    }
                    _ => {}
                }
            }
            Event::Text(ref e) if in_mt && fallback_depth == 0 && rpr_change_depth == 0 => {
                let text = e.xml10_content().into_owned();
                let in_lin_frac = f_stack.last().is_some_and(|f| f.is_lin);
                if !mr_is_nor && !in_lin_frac && text.contains('/') {
                    issues.push(OmmlIssue {
                        code: "OMML001".to_string(),
                        message: "slash '/' found inside <m:t>; use stacked <m:f> fraction instead"
                            .to_string(),
                        snippet: text.clone(),
                    });
                }
                if !mr_is_nor && has_disallowed_ascii_minus(&text) {
                    issues.push(OmmlIssue {
                        code: "OMML003".to_string(),
                        message: "ASCII hyphen '-' found inside <m:t>; use Unicode minus '−' (U+2212) instead".to_string(),
                        snippet: text,
                    });
                }
            }
            Event::GeneralRef(ref e) if in_mt && fallback_depth == 0 && rpr_change_depth == 0 => {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    let text = t.into_owned();
                    let in_lin_frac = f_stack.last().is_some_and(|f| f.is_lin);
                    if !mr_is_nor && !in_lin_frac && text.contains('/') {
                        issues.push(OmmlIssue {
                            code: "OMML001".to_string(),
                            message:
                                "slash '/' found inside <m:t>; use stacked <m:f> fraction instead"
                                    .to_string(),
                            snippet: text.clone(),
                        });
                    }
                    if !mr_is_nor && has_disallowed_ascii_minus(&text) {
                        issues.push(OmmlIssue {
                            code: "OMML003".to_string(),
                            message: "ASCII hyphen '-' found inside <m:t>; use Unicode minus '−' (U+2212) instead".to_string(),
                            snippet: text,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    issues
}

fn canonical_rfonts_xml(target_font: &str) -> String {
    let esc = escape_xml_attr(target_font);
    format!(r#"<w:rFonts w:ascii="{esc}" w:hAnsi="{esc}" w:cs="{esc}"/>"#)
}

fn rfonts_matches_target(e: &BytesStart<'_>, target_font: &str, skip_east_asia: bool) -> bool {
    let mut ascii: Option<String> = None;
    let mut hansi: Option<String> = None;
    for a in e.attributes().flatten() {
        let key = a.key.as_ref();
        let val = a.value.trim().to_string();
        match key {
            "w:ascii" => ascii = Some(val),
            "w:hAnsi" => hansi = Some(val),
            "w:cs" => {
                if !val.is_empty() && !val.eq_ignore_ascii_case(target_font) {
                    return false;
                }
            }
            "w:eastAsia" => {
                if !skip_east_asia && !val.is_empty() && !val.eq_ignore_ascii_case(target_font) {
                    return false;
                }
            }
            "w:asciiTheme" | "w:hAnsiTheme" | "w:csTheme" => return false,
            "w:eastAsiaTheme" if !skip_east_asia => return false,
            _ => {}
        }
    }
    ascii
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case(target_font))
        && hansi
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case(target_font))
}

fn is_plain_math_token(s: &str) -> bool {
    let mut has_non_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            continue;
        }
        has_non_ws = true;
        if !(c.is_ascii_digit()
            || matches!(
                c,
                '+' | '-' | '\u{2212}' | '=' | ',' | '.' | '(' | ')' | '[' | ']' | '|' | '#'
            ))
        {
            return false;
        }
    }
    has_non_ws
}

fn normalize_sty_val(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim) {
        Some("p" | "b" | "i" | "bi") => None,
        Some(s) if s.eq_ignore_ascii_case("p") || s.eq_ignore_ascii_case("plain") => Some("p"),
        Some(s) if s.eq_ignore_ascii_case("b") || s.eq_ignore_ascii_case("bold") => Some("b"),
        Some(s) if s.eq_ignore_ascii_case("i") || s.eq_ignore_ascii_case("italic") => Some("i"),
        Some(s)
            if s.eq_ignore_ascii_case("bi")
                || s.eq_ignore_ascii_case("bold-italic")
                || s.eq_ignore_ascii_case("bolditalic") =>
        {
            Some("bi")
        }
        _ => Some("i"),
    }
}

#[derive(Default)]
struct WrprScan {
    open_tag_end: usize,
    empty_span: Option<ByteSpan>,
    rstyle_end: Option<usize>,
    open_rfonts: Option<(usize, bool)>,
    rfonts_spans: Vec<(ByteSpan, bool)>,
    has_bold: bool,
    bold_off: bool,
    has_italic: bool,
    italic_off: bool,
}

impl WrprScan {
    fn new_open(open_tag_end: usize) -> Self {
        Self {
            open_tag_end,
            ..Default::default()
        }
    }

    fn new_empty(span: ByteSpan) -> Self {
        Self {
            empty_span: Some(span),
            ..Default::default()
        }
    }
}

struct CtrlPrScan {
    open_tag_end: usize,
    in_wrpr: bool,
    wrpr: Option<WrprScan>,
}

struct MrScan {
    open_tag_end: usize,
    in_mrpr: bool,
    mrpr_empty_span: Option<ByteSpan>,
    mrpr_end_tag_start: Option<usize>,
    mrpr_after_end: Option<usize>,
    mrpr_post_sty_pos: Option<usize>,
    has_nor: bool,
    open_sty: Option<(usize, Option<String>)>,
    sty_span: Option<(ByteSpan, Option<String>)>,
    in_wrpr: bool,
    wrpr: Option<WrprScan>,
    in_mt: bool,
    mt_text: String,
    mt_text_spans: Vec<(ByteSpan, usize)>,
}

impl MrScan {
    fn new(open_tag_end: usize) -> Self {
        Self {
            open_tag_end,
            in_mrpr: false,
            mrpr_empty_span: None,
            mrpr_end_tag_start: None,
            mrpr_after_end: None,
            mrpr_post_sty_pos: None,
            has_nor: false,
            open_sty: None,
            sty_span: None,
            in_wrpr: false,
            wrpr: None,
            in_mt: false,
            mt_text: String::new(),
            mt_text_spans: Vec::new(),
        }
    }
}

fn process_wrpr(
    wrpr: &WrprScan,
    target_font: &str,
    patches: &mut PatchSet,
    rep: &mut MathFormatReport,
) {
    if !wrpr.rfonts_spans.is_empty() {
        for (span, matches) in &wrpr.rfonts_spans {
            if !*matches {
                patches.replace(*span, canonical_rfonts_xml(target_font));
                rep.fonts_updated += 1;
            }
        }
    } else if let Some(empty_span) = wrpr.empty_span {
        patches.replace(
            empty_span,
            format!("<w:rPr>{}</w:rPr>", canonical_rfonts_xml(target_font)),
        );
        rep.fonts_inserted += 1;
    } else {
        let pos = wrpr.rstyle_end.unwrap_or(wrpr.open_tag_end);
        patches.insert_at(pos, canonical_rfonts_xml(target_font));
        rep.fonts_inserted += 1;
    }
}

fn extract_m_val(e: &BytesStart<'_>) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == "m:val" || a.key.as_ref() == "w:val" {
            return Some(a.value.into_owned());
        }
    }
    None
}

fn handle_wrpr_start(
    wrpr: &mut WrprScan,
    e: &BytesStart<'_>,
    ev_start: usize,
    target_font: &str,
    skip_east_asia: bool,
) {
    match e.name().as_ref() {
        "w:rFonts" => {
            let matches = rfonts_matches_target(e, target_font, skip_east_asia);
            wrpr.open_rfonts = Some((ev_start, matches));
        }
        "w:b" => {
            if attr_is_on(e) {
                wrpr.has_bold = true;
            } else {
                wrpr.bold_off = true;
            }
        }
        "w:i" => {
            if attr_is_on(e) {
                wrpr.has_italic = true;
            } else {
                wrpr.italic_off = true;
            }
        }
        _ => {}
    }
}

fn handle_wrpr_empty(
    wrpr: &mut WrprScan,
    e: &BytesStart<'_>,
    ev_start: usize,
    ev_end: usize,
    target_font: &str,
    skip_east_asia: bool,
) {
    match e.name().as_ref() {
        "w:rStyle" => {
            wrpr.rstyle_end = Some(ev_end);
        }
        "w:rFonts" => {
            let matches = rfonts_matches_target(e, target_font, skip_east_asia);
            wrpr.rfonts_spans.push((
                ByteSpan {
                    start: ev_start,
                    end: ev_end,
                },
                matches,
            ));
        }
        "w:b" => {
            if attr_is_on(e) {
                wrpr.has_bold = true;
            } else {
                wrpr.bold_off = true;
            }
        }
        "w:i" => {
            if attr_is_on(e) {
                wrpr.has_italic = true;
            } else {
                wrpr.italic_off = true;
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy)]
struct ParaFrame {
    index: usize,
    start: usize,
}

fn sort_target_paras(target_paras: Option<&[(usize, ByteSpan)]>) -> Option<Vec<(usize, ByteSpan)>> {
    target_paras.map(|targets| {
        let mut sorted = targets.to_vec();
        sorted.sort_unstable_by_key(|(idx, s)| (s.start, s.len(), *idx));
        sorted
    })
}

fn resolve_target_para(
    targets: &[(usize, ByteSpan)],
    math_start: usize,
    current_p: Option<ParaFrame>,
    xml: &str,
) -> Option<usize> {
    let prefix_end = targets.partition_point(|(_, s)| s.start <= math_start);
    let (matched_idx, matched_span) = targets[..prefix_end]
        .iter()
        .filter(|(_, s)| s.start <= math_start && math_start < s.end)
        .min_by_key(|(_, s)| s.len())
        .copied()?;

    if let Some(cur_p) = current_p
        && cur_p.start > matched_span.start
    {
        let tail = xml.as_bytes().get(matched_span.start..).unwrap_or(&[]);
        if tail.starts_with(b"<w:p>") || tail.starts_with(b"<w:p ") {
            return None;
        }
    }
    Some(matched_idx)
}

/// Normalizes OMML math runs and `<m:ctrlPr>` elements inside `xml` using
/// byte-span `PatchSet` operations:
/// - Ensures `<w:rFonts>` uses `opts.font` (default `"Cambria Math"`);
/// - Normalizes `<m:sty>` (promoting `<w:b>`/`<w:i>` and upright plain digits/operators);
/// - Optionally converts ASCII `-` (U+002D) to Unicode minus `−` (U+2212) inside math `<m:t>` runs (`fix_minus`), skipping `<m:nor/>` prose runs and `<mc:Fallback>`.
pub fn normalize_omml_xml(
    xml: &str,
    opts: &MathFormatOptions,
) -> Result<(String, MathFormatReport), SpanError> {
    match normalize_omml_xml_in_spans(xml, opts, None) {
        Ok(res) => Ok(res),
        Err(OmmlError::Span(err)) => Err(err),
        Err(other) => Err(SpanError::XmlParse {
            offset: 0,
            detail: other.to_string(),
        }),
    }
}

/// Scoped variant of [`normalize_omml_xml`] that restricts normalization to
/// `<m:oMath>` / `<m:oMathPara>` elements inside `target_paras` (when `Some`)
/// and populates [`MathFormatReport::patched_paras`] with the sorted,
/// deduplicated indices of paragraphs that received at least one patch.
pub fn normalize_omml_xml_in_spans(
    xml: &str,
    opts: &MathFormatOptions,
    target_paras: Option<&[(usize, ByteSpan)]>,
) -> Result<(String, MathFormatReport), OmmlError> {
    let target_font = if opts.font.trim().is_empty() {
        "Cambria Math"
    } else {
        opts.font.trim()
    };

    let sorted_targets = sort_target_paras(target_paras);
    let mut rep = MathFormatReport {
        font: target_font.to_string(),
        ..Default::default()
    };
    let mut patches = PatchSet::new();

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth: usize = 0;
    let mut rpr_change_depth: usize = 0;
    let mut math_depth: usize = 0;
    let mut active_math_in_scope = false;
    let mut active_math_para: Option<usize> = None;
    let mut next_para_idx: usize = 0;
    let mut p_stack: Vec<ParaFrame> = Vec::new();
    let mut cur_ctrl: Option<CtrlPrScan> = None;
    let mut cur_mr: Option<MrScan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: reader.buffer_position() as usize,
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
                if qn.as_ref() == "w:p" {
                    let idx = next_para_idx;
                    next_para_idx += 1;
                    p_stack.push(ParaFrame {
                        index: idx,
                        start: ev_start,
                    });
                    continue;
                }
                if qn.as_ref() == "w:rPrChange" {
                    rpr_change_depth += 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    continue;
                }

                match qn.as_ref() {
                    "m:oMathPara" | "m:oMath" => {
                        if math_depth == 0 {
                            if let Some(targets) = sorted_targets.as_deref() {
                                active_math_para = resolve_target_para(
                                    targets,
                                    ev_start,
                                    p_stack.last().copied(),
                                    xml,
                                );
                                active_math_in_scope = active_math_para.is_some();
                            } else {
                                active_math_in_scope = true;
                                active_math_para = p_stack.last().map(|p| p.index);
                            }
                            if active_math_in_scope {
                                rep.math_blocks_scanned += 1;
                            }
                        }
                        math_depth += 1;
                    }
                    _ if math_depth > 0 && active_math_in_scope => match qn.as_ref() {
                        "m:ctrlPr" if cur_mr.is_none() => {
                            cur_ctrl = Some(CtrlPrScan {
                                open_tag_end: ev_end,
                                in_wrpr: false,
                                wrpr: None,
                            });
                        }
                        "m:r" => {
                            rep.runs_scanned += 1;
                            cur_mr = Some(MrScan::new(ev_end));
                        }
                        "m:rPr" => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_mrpr = true;
                            }
                        }
                        "m:nor" => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_mrpr
                                && attr_is_on(e)
                            {
                                mr.has_nor = true;
                            }
                        }
                        "m:sty" => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_mrpr
                            {
                                mr.open_sty = Some((ev_start, extract_m_val(e)));
                            }
                        }
                        "m:brk" | "m:aln" => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_mrpr
                                && mr.mrpr_post_sty_pos.is_none()
                            {
                                mr.mrpr_post_sty_pos = Some(ev_start);
                            }
                        }
                        "w:rPr" => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_wrpr = true;
                                if mr.wrpr.is_none() {
                                    mr.wrpr = Some(WrprScan::new_open(ev_end));
                                }
                            } else if let Some(ctrl) = cur_ctrl.as_mut() {
                                ctrl.in_wrpr = true;
                                if ctrl.wrpr.is_none() {
                                    ctrl.wrpr = Some(WrprScan::new_open(ev_end));
                                }
                            }
                        }
                        "m:t" => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_mt = true;
                            }
                        }
                        _ => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_wrpr
                                && let Some(wrpr) = mr.wrpr.as_mut()
                            {
                                handle_wrpr_start(wrpr, e, ev_start, target_font, mr.has_nor);
                            } else if let Some(ctrl) = cur_ctrl.as_mut()
                                && ctrl.in_wrpr
                                && let Some(wrpr) = ctrl.wrpr.as_mut()
                            {
                                handle_wrpr_start(wrpr, e, ev_start, target_font, false);
                            }
                        }
                    },
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:p" {
                    next_para_idx += 1;
                    continue;
                }
                if rpr_change_depth > 0 || math_depth == 0 || !active_math_in_scope {
                    continue;
                }
                if e.name().as_ref() == "w:rPrChange" {
                    continue;
                }
                match e.name().as_ref() {
                    "m:ctrlPr" if cur_mr.is_none() => {
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            format!(
                                "<m:ctrlPr><w:rPr>{}</w:rPr></m:ctrlPr>",
                                canonical_rfonts_xml(target_font)
                            ),
                        );
                        rep.fonts_inserted += 1;
                        if let Some(p_idx) = active_math_para {
                            rep.patched_paras.push(p_idx);
                        }
                    }
                    "m:rPr" => {
                        if let Some(mr) = cur_mr.as_mut() {
                            mr.mrpr_empty_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            mr.mrpr_after_end = Some(ev_end);
                        }
                    }
                    "m:nor" => {
                        if let Some(mr) = cur_mr.as_mut()
                            && mr.in_mrpr
                            && attr_is_on(e)
                        {
                            mr.has_nor = true;
                        }
                    }
                    "m:sty" => {
                        if let Some(mr) = cur_mr.as_mut()
                            && mr.in_mrpr
                        {
                            mr.sty_span = Some((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                extract_m_val(e),
                            ));
                        }
                    }
                    "m:brk" | "m:aln" => {
                        if let Some(mr) = cur_mr.as_mut()
                            && mr.in_mrpr
                            && mr.mrpr_post_sty_pos.is_none()
                        {
                            mr.mrpr_post_sty_pos = Some(ev_start);
                        }
                    }
                    "w:rPr" => {
                        let span = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        if let Some(mr) = cur_mr.as_mut() {
                            if mr.wrpr.is_none() {
                                mr.wrpr = Some(WrprScan::new_empty(span));
                            }
                        } else if let Some(ctrl) = cur_ctrl.as_mut()
                            && ctrl.wrpr.is_none()
                        {
                            ctrl.wrpr = Some(WrprScan::new_empty(span));
                        }
                    }
                    _ => {
                        if let Some(mr) = cur_mr.as_mut()
                            && mr.in_wrpr
                            && let Some(wrpr) = mr.wrpr.as_mut()
                        {
                            handle_wrpr_empty(wrpr, e, ev_start, ev_end, target_font, mr.has_nor);
                        } else if let Some(ctrl) = cur_ctrl.as_mut()
                            && ctrl.in_wrpr
                            && let Some(wrpr) = ctrl.wrpr.as_mut()
                        {
                            handle_wrpr_empty(wrpr, e, ev_start, ev_end, target_font, false);
                        }
                    }
                }
            }
            Event::Text(ref e)
                if fallback_depth == 0
                    && rpr_change_depth == 0
                    && math_depth > 0
                    && active_math_in_scope =>
            {
                if let Some(mr) = cur_mr.as_mut()
                    && mr.in_mt
                {
                    let t = e.xml10_content();
                    let s = t.as_ref();
                    mr.mt_text.push_str(s);
                    let minus_cnt = s.matches('-').count();
                    if minus_cnt > 0 {
                        mr.mt_text_spans.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            minus_cnt,
                        ));
                    }
                }
            }
            Event::GeneralRef(ref e)
                if fallback_depth == 0
                    && rpr_change_depth == 0
                    && math_depth > 0
                    && active_math_in_scope =>
            {
                if let Some(mr) = cur_mr.as_mut()
                    && mr.in_mt
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    let s = t.as_ref();
                    mr.mt_text.push_str(s);
                    let minus_cnt = s.matches('-').count();
                    if minus_cnt > 0 {
                        mr.mt_text_spans.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            minus_cnt,
                        ));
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
                if qn.as_ref() == "w:p" {
                    p_stack.pop();
                    continue;
                }
                if qn.as_ref() == "w:rPrChange" {
                    rpr_change_depth = rpr_change_depth.saturating_sub(1);
                    continue;
                }
                if rpr_change_depth > 0 {
                    continue;
                }

                match qn.as_ref() {
                    "m:oMathPara" | "m:oMath" => {
                        math_depth = math_depth.saturating_sub(1);
                        if math_depth == 0 {
                            active_math_in_scope = false;
                            active_math_para = None;
                            cur_ctrl = None;
                            cur_mr = None;
                        }
                    }
                    _ if math_depth > 0 && active_math_in_scope => match qn.as_ref() {
                        "m:rPr" => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_mrpr = false;
                                mr.mrpr_end_tag_start = Some(ev_start);
                                mr.mrpr_after_end = Some(ev_end);
                            }
                        }
                        "m:sty" => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_mrpr
                                && let Some((start, val)) = mr.open_sty.take()
                            {
                                mr.sty_span = Some((ByteSpan { start, end: ev_end }, val));
                            }
                        }
                        "w:rPr" => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_wrpr = false;
                            } else if let Some(ctrl) = cur_ctrl.as_mut() {
                                ctrl.in_wrpr = false;
                            }
                        }
                        "w:rStyle" => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_wrpr
                                && let Some(wrpr) = mr.wrpr.as_mut()
                            {
                                wrpr.rstyle_end = Some(ev_end);
                            } else if let Some(ctrl) = cur_ctrl.as_mut()
                                && ctrl.in_wrpr
                                && let Some(wrpr) = ctrl.wrpr.as_mut()
                            {
                                wrpr.rstyle_end = Some(ev_end);
                            }
                        }
                        "w:rFonts" => {
                            if let Some(mr) = cur_mr.as_mut()
                                && mr.in_wrpr
                                && let Some(wrpr) = mr.wrpr.as_mut()
                                && let Some((start, matches)) = wrpr.open_rfonts.take()
                            {
                                wrpr.rfonts_spans
                                    .push((ByteSpan { start, end: ev_end }, matches));
                            } else if let Some(ctrl) = cur_ctrl.as_mut()
                                && ctrl.in_wrpr
                                && let Some(wrpr) = ctrl.wrpr.as_mut()
                                && let Some((start, matches)) = wrpr.open_rfonts.take()
                            {
                                wrpr.rfonts_spans
                                    .push((ByteSpan { start, end: ev_end }, matches));
                            }
                        }
                        "m:t" => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_mt = false;
                            }
                        }
                        "m:ctrlPr" if cur_mr.is_none() => {
                            if let Some(ctrl) = cur_ctrl.take() {
                                let before = patches.len();
                                if let Some(wrpr) = ctrl.wrpr.as_ref() {
                                    process_wrpr(wrpr, target_font, &mut patches, &mut rep);
                                } else {
                                    patches.insert_at(
                                        ctrl.open_tag_end,
                                        format!(
                                            "<w:rPr>{}</w:rPr>",
                                            canonical_rfonts_xml(target_font)
                                        ),
                                    );
                                    rep.fonts_inserted += 1;
                                }
                                if patches.len() > before
                                    && let Some(p_idx) = active_math_para
                                {
                                    rep.patched_paras.push(p_idx);
                                }
                            }
                        }
                        "m:r" => {
                            if let Some(mr) = cur_mr.take() {
                                let before = patches.len();
                                let desired_sty: Option<&'static str> =
                                    if opts.normalize_sty && !mr.has_nor && mr.sty_span.is_none() {
                                        if let Some(wrpr) = mr.wrpr.as_ref() {
                                            if wrpr.has_bold
                                                && !wrpr.bold_off
                                                && wrpr.has_italic
                                                && !wrpr.italic_off
                                            {
                                                Some("bi")
                                            } else if wrpr.has_bold && !wrpr.bold_off {
                                                Some("b")
                                            } else if wrpr.italic_off
                                                || is_plain_math_token(&mr.mt_text)
                                            {
                                                Some("p")
                                            } else {
                                                None
                                            }
                                        } else if is_plain_math_token(&mr.mt_text) {
                                            Some("p")
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    };

                                let rfonts = canonical_rfonts_xml(target_font);
                                match (mr.mrpr_empty_span, mr.mrpr_after_end, mr.wrpr.as_ref()) {
                                    (None, None, None) => {
                                        let mut ins = String::new();
                                        if let Some(sty) = desired_sty {
                                            ins.push_str(&format!(
                                                r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#
                                            ));
                                            rep.sty_normalized += 1;
                                        }
                                        ins.push_str(&format!("<w:rPr>{rfonts}</w:rPr>"));
                                        rep.fonts_inserted += 1;
                                        patches.insert_at(mr.open_tag_end, ins);
                                    }
                                    (None, None, Some(wrpr)) => {
                                        if let Some(sty) = desired_sty {
                                            patches.insert_at(
                                                mr.open_tag_end,
                                                format!(r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#),
                                            );
                                            rep.sty_normalized += 1;
                                        }
                                        process_wrpr(wrpr, target_font, &mut patches, &mut rep);
                                    }
                                    (Some(mrpr_span), _, None) => {
                                        if let Some(sty) = desired_sty {
                                            patches.replace(
                                                mrpr_span,
                                                format!(
                                                    r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr><w:rPr>{rfonts}</w:rPr>"#
                                                ),
                                            );
                                            rep.sty_normalized += 1;
                                        } else {
                                            patches.insert_at(
                                                mrpr_span.end,
                                                format!("<w:rPr>{rfonts}</w:rPr>"),
                                            );
                                        }
                                        rep.fonts_inserted += 1;
                                    }
                                    (Some(mrpr_span), _, Some(wrpr)) => {
                                        if let Some(sty) = desired_sty {
                                            patches.replace(
                                                mrpr_span,
                                                format!(r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#),
                                            );
                                            rep.sty_normalized += 1;
                                        }
                                        process_wrpr(wrpr, target_font, &mut patches, &mut rep);
                                    }
                                    (None, Some(after_mrpr), wrpr_opt) => {
                                        if let Some((span, cur_val)) = mr.sty_span.as_ref() {
                                            if opts.normalize_sty
                                                && let Some(norm) =
                                                    normalize_sty_val(cur_val.as_deref())
                                            {
                                                patches.replace(
                                                    *span,
                                                    format!(r#"<m:sty m:val="{norm}"/>"#),
                                                );
                                                rep.sty_normalized += 1;
                                            }
                                        } else if let Some(sty) = desired_sty
                                            && let Some(end_mrpr) = mr.mrpr_end_tag_start
                                        {
                                            let pos = mr.mrpr_post_sty_pos.unwrap_or(end_mrpr);
                                            patches.insert_at(
                                                pos,
                                                format!(r#"<m:sty m:val="{sty}"/>"#),
                                            );
                                            rep.sty_normalized += 1;
                                        }
                                        if let Some(wrpr) = wrpr_opt {
                                            process_wrpr(wrpr, target_font, &mut patches, &mut rep);
                                        } else {
                                            patches.insert_at(
                                                after_mrpr,
                                                format!("<w:rPr>{rfonts}</w:rPr>"),
                                            );
                                            rep.fonts_inserted += 1;
                                        }
                                    }
                                }

                                if opts.fix_minus && !mr.has_nor {
                                    for (span, minus_cnt) in &mr.mt_text_spans {
                                        let fixed =
                                            xml[span.start..span.end].replace('-', "\u{2212}");
                                        patches.replace(*span, fixed);
                                        rep.minus_fixed += *minus_cnt;
                                    }
                                }
                                if patches.len() > before
                                    && let Some(p_idx) = active_math_para
                                {
                                    rep.patched_paras.push(p_idx);
                                }
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            _ => {}
        }
    }

    rep.patched_paras.sort_unstable();
    rep.patched_paras.dedup();
    rep.total_patches = patches.len();
    if patches.is_empty() {
        return Ok((xml.to_string(), rep));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lint_omml_flags_omml002_and_omml003_and_skips_normal_text() {
        let bad = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:f><m:fPr><m:ctrlPr><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr></m:ctrlPr></m:fPr>"#,
            r#"<m:num><m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>a-b</m:t></m:r></m:num>"#,
            r#"<m:den><m:r><m:rPr><m:nor/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>multi-model</m:t></m:r></m:den>"#,
            r#"</m:f></m:oMath>"#,
        );
        let issues = lint_omml(bad);
        assert_eq!(issues.iter().filter(|i| i.code == "OMML002").count(), 2);
        assert_eq!(issues.iter().filter(|i| i.code == "OMML003").count(), 1);
        assert!(
            issues
                .iter()
                .any(|i| i.code == "OMML003" && i.snippet == "a-b")
        );
    }

    #[test]
    fn normalize_omml_xml_fixes_fonts_sty_and_minus_via_patchset_and_is_idempotent() {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr><w:t>2020-2025</w:t></w:r>"#,
            r#"<m:oMath>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>x-y</m:t></m:r>"#,
            r#"<m:r><m:t>-1</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:b/></w:rPr><m:t>A</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:nor/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>multi-model</m:t></m:r>"#,
            r#"</m:oMath></w:p></w:body></w:document>"#,
        );

        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
        };
        let (updated, rep) = normalize_omml_xml(xml, &opts).unwrap();
        assert_eq!(rep.math_blocks_scanned, 1);
        assert_eq!(rep.runs_scanned, 4);
        assert_eq!(rep.fonts_updated, 1);
        assert_eq!(rep.fonts_inserted, 2);
        assert_eq!(rep.sty_normalized, 2);
        assert_eq!(rep.minus_fixed, 2);

        // Prose run outside <m:oMath> and <m:nor/> run inside <m:oMath> are untouched.
        assert!(updated.contains("<w:t>2020-2025</w:t>"));
        assert!(updated.contains("<m:t>multi-model</m:t>"));
        // Math runs are normalized.
        assert!(updated.contains("<m:t>x\u{2212}y</m:t>"));
        assert!(updated.contains(r#"<m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>−1</m:t>"#));
        assert!(updated.contains(r#"<m:rPr><m:sty m:val="b"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/><w:b/></w:rPr><m:t>A</m:t>"#));
        assert!(
            lint_omml(&updated).is_empty(),
            "unexpected issues: {:?}",
            lint_omml(&updated)
        );

        // Second pass must be a clean 0-patch no-op.
        let (updated2, rep2) = normalize_omml_xml(&updated, &opts).unwrap();
        assert_eq!(updated2, updated);
        assert_eq!(rep2.total_patches, 0);
    }

    #[test]
    fn lint_omml_allows_native_word_cs_times_new_roman_with_cambria_math() {
        let native_word = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:f><m:fPr><m:ctrlPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Times New Roman"/></w:rPr></m:ctrlPr></m:fPr>"#,
            r#"<m:num><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Times New Roman"/></w:rPr><m:t>x</m:t></m:r></m:num>"#,
            r#"<m:den><m:r><w:rPr><w:rFonts w:cs="times new roman" w:hAnsi="CAMBRIA MATH" w:ascii="cambria math"/></w:rPr><m:t>y</m:t></m:r></m:den>"#,
            r#"</m:f>"#,
            r#"<m:r><m:rPr><m:nor/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:eastAsia="宋体" w:cs="Times New Roman"/></w:rPr><m:t>note</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let native_issues = lint_omml(native_word);
        assert!(
            native_issues.is_empty(),
            "unexpected OMML issues: {native_issues:?}"
        );

        // Non-Cambria ascii/hAnsi still triggers OMML002.
        let tnr_ascii = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>x</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let tnr_issues = lint_omml(tnr_ascii);
        assert_eq!(tnr_issues.iter().filter(|i| i.code == "OMML002").count(), 1);

        // Non-Times New Roman w:cs (e.g. Arial / SimSun) still triggers OMML002.
        let arial_cs = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Arial"/></w:rPr><m:t>x</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="SimSun"/></w:rPr><m:t>y</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let arial_issues = lint_omml(arial_cs);
        assert_eq!(
            arial_issues.iter().filter(|i| i.code == "OMML002").count(),
            2
        );

        // Standalone w:cs="Times New Roman" or partial Cambria Math with w:cs="Times New Roman"
        // is exempted when neither w:ascii nor w:hAnsi specifies a non-Cambria font.
        let standalone_cs = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:cs="Times New Roman"/></w:rPr><m:t>x</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:cs="Times New Roman"/></w:rPr><m:t>y</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:hAnsi="Cambria Math" w:cs="Times New Roman"/></w:rPr><m:t>z</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let standalone_issues = lint_omml(standalone_cs);
        assert!(
            standalone_issues.is_empty(),
            "standalone/inherited Cambria Math with w:cs=\"Times New Roman\" should not trigger OMML002: {standalone_issues:?}"
        );

        // Standalone w:cs="Arial" or non-Cambria w:ascii with w:cs="Times New Roman" still triggers OMML002.
        let bad_cs_or_ascii = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:cs="Arial"/></w:rPr><m:t>x</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:cs="Times New Roman"/></w:rPr><m:t>y</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let bad_cs_or_ascii_issues = lint_omml(bad_cs_or_ascii);
        assert_eq!(
            bad_cs_or_ascii_issues
                .iter()
                .filter(|i| i.code == "OMML002")
                .count(),
            2
        );

        // Non-Cambria w:eastAsia on a non-prose math run still triggers OMML002 without blaming w:cs.
        let bad_ea = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Times New Roman" w:eastAsia="SimSun"/></w:rPr><m:t>x</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let bad_ea_issues = lint_omml(bad_ea);
        assert_eq!(bad_ea_issues.len(), 1);
        assert_eq!(bad_ea_issues[0].code, "OMML002");
        assert!(bad_ea_issues[0].message.contains(r#"w:eastAsia="SimSun""#));
        assert!(!bad_ea_issues[0].message.contains("Times New Roman"));
    }

    #[test]
    fn skips_w_rpr_change_subtrees_in_lint_and_normalize() {
        let mr_change = concat!(
            r#"<w:rPrChange w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:b/><w:i/></w:rPr>"#,
            r#"</w:rPrChange>"#,
        );
        let ctrl_change = concat!(
            r#"<w:rPrChange w:id="2" w:author="Alice" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr>"#,
            r#"</w:rPrChange>"#,
        );

        // (a) Zero false OMML002 warnings when live fonts are Cambria Math and historical fonts live in <w:rPrChange>.
        let clean_with_history = format!(
            concat!(
                r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<m:f><m:fPr><m:ctrlPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/>{ctrl_change}</w:rPr></m:ctrlPr></m:fPr>"#,
                r#"<m:num><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/>{mr_change}</w:rPr><m:t>x</m:t></m:r></m:num>"#,
                r#"<m:den><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>y</m:t></m:r></m:den>"#,
                r#"</m:f></m:oMath>"#,
            ),
            ctrl_change = ctrl_change,
            mr_change = mr_change,
        );
        let issues = lint_omml(&clean_with_history);
        assert!(issues.is_empty(), "unexpected OMML issues: {issues:?}");

        // (b), (c), (d): normalize_omml_xml keeps <w:rPrChange> byte-for-byte intact,
        // does not leak historical <w:b/>/<w:i/> into live <m:sty>, and inserts live <w:rFonts> when missing.
        let missing_live_fonts = format!(
            concat!(
                r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<m:f><m:fPr><m:ctrlPr><w:rPr>{ctrl_change}</w:rPr></m:ctrlPr></m:fPr>"#,
                r#"<m:num><m:r><w:rPr>{mr_change}</w:rPr><m:t>x</m:t></m:r></m:num>"#,
                r#"<m:den><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>y</m:t></m:r></m:den>"#,
                r#"</m:f></m:oMath>"#,
            ),
            ctrl_change = ctrl_change,
            mr_change = mr_change,
        );
        // Zero OMML002 warnings even before normalization because <w:rPrChange> is skipped.
        assert!(lint_omml(&missing_live_fonts).is_empty());

        let opts = MathFormatOptions::default();
        let (updated, rep) = normalize_omml_xml(&missing_live_fonts, &opts).unwrap();
        assert_eq!(rep.fonts_inserted, 2);
        assert_eq!(rep.fonts_updated, 0);
        assert_eq!(rep.sty_normalized, 0);
        assert!(updated.contains(mr_change));
        assert!(updated.contains(ctrl_change));
        assert!(!updated.contains(r#"<m:sty m:val="b"/>"#));
        assert!(!updated.contains(r#"<m:sty m:val="bi"/>"#));
        assert!(!updated.contains(r#"<m:sty m:val="i"/>"#));
        assert!(updated.contains(&format!(
            r#"<m:ctrlPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/>{ctrl_change}</w:rPr></m:ctrlPr>"#
        )));
        assert!(updated.contains(&format!(
            r#"<m:num><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/>{mr_change}</w:rPr><m:t>x</m:t></m:r></m:num>"#
        )));
        assert!(lint_omml(&updated).is_empty());

        // Second pass must be a 0-patch no-op.
        let (updated2, rep2) = normalize_omml_xml(&updated, &opts).unwrap();
        assert_eq!(updated2, updated);
        assert_eq!(rep2.total_patches, 0);
    }

    #[test]
    fn lint_omml_exempts_coordinate_pair_labels_but_flags_arithmetic_minus() {
        let exempt_xml = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>ϕ-p</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>φ-p</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>lat-p</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>lon-lat</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let exempt_issues = lint_omml(exempt_xml);
        assert!(
            exempt_issues.iter().all(|i| i.code != "OMML003"),
            "coordinate-pair labels should not trigger OMML003: {exempt_issues:?}"
        );

        let arithmetic_xml = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>a-b</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>-x</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>10^-2</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>x - y</m:t></m:r>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>-2.5</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        let arithmetic_issues: Vec<_> = lint_omml(arithmetic_xml)
            .into_iter()
            .filter(|i| i.code == "OMML003")
            .collect();
        assert_eq!(arithmetic_issues.len(), 5, "{arithmetic_issues:?}");
    }

    #[test]
    fn lint_omml_skips_omml001_inside_nor_and_linear_fraction() {
        let exempt_xml = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:r><m:rPr><m:nor/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>km/h</m:t></m:r>"#,
            r#"<m:f><m:fPr><m:type m:val="lin"/></m:fPr><m:num><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>a/b</m:t></m:r></m:num><m:den><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>c</m:t></m:r></m:den></m:f>"#,
            r#"</m:oMath>"#,
        );
        let exempt_issues = lint_omml(exempt_xml);
        assert!(
            exempt_issues.iter().all(|i| i.code != "OMML001"),
            "nor and linear fraction should not trigger OMML001: {exempt_issues:?}"
        );

        let bare_slash = r#"<m:oMath><m:r><m:t>dE/dt</m:t></m:r></m:oMath>"#;
        let bare_issues = lint_omml(bare_slash);
        assert_eq!(
            bare_issues.iter().filter(|i| i.code == "OMML001").count(),
            1
        );
    }

    #[test]
    fn normalize_omml_xml_in_spans_scopes_patches_and_populates_patched_paras() {
        let p0 = r#"<w:p><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>x-1</m:t></m:r></m:oMath></w:p>"#;
        let p1 = r#"<w:p><w:r><w:t>clean prose</w:t></w:r><m:oMath><m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>1</m:t></m:r></m:oMath></w:p>"#;
        let p2 = r#"<w:p><m:oMath><m:r><m:t>y-2</m:t></m:r></m:oMath></w:p>"#;
        let xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>{p0}{p1}{p2}</w:body></w:document>"#
        );

        let idx = wordx_span::DocumentIndex::parse(&xml).unwrap();
        assert_eq!(idx.paragraphs.len(), 3);
        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
        };

        // Scope strictly to paragraphs 1 (already clean) and 2 (dirty): paragraph 0 must remain untouched.
        let targets = [
            (idx.paragraphs[1].index, idx.paragraphs[1].span),
            (idx.paragraphs[2].index, idx.paragraphs[2].span),
        ];
        let (scoped, rep) = normalize_omml_xml_in_spans(&xml, &opts, Some(&targets)).unwrap();
        assert_eq!(rep.math_blocks_scanned, 2);
        assert_eq!(rep.patched_paras, vec![2]);
        assert!(scoped.contains("<m:t>x-1</m:t>"));
        assert!(scoped.contains("<m:t>y\u{2212}2</m:t>"));

        // Second pass on same scope is a 0-patch no-op.
        let idx2 = wordx_span::DocumentIndex::parse(&scoped).unwrap();
        let targets2 = [
            (idx2.paragraphs[1].index, idx2.paragraphs[1].span),
            (idx2.paragraphs[2].index, idx2.paragraphs[2].span),
        ];
        let (scoped2, rep2) = normalize_omml_xml_in_spans(&scoped, &opts, Some(&targets2)).unwrap();
        assert_eq!(scoped2, scoped);
        assert_eq!(rep2.total_patches, 0);
        assert!(rep2.patched_paras.is_empty());

        // Whole-doc target_paras populates all dirty paragraph indices cleanly.
        let all_targets: Vec<_> = idx.paragraphs.iter().map(|p| (p.index, p.span)).collect();
        let (_full, rep_full) =
            normalize_omml_xml_in_spans(&xml, &opts, Some(&all_targets)).unwrap();
        assert_eq!(rep_full.patched_paras, vec![0, 2]);
    }
}
