use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, PatchSet, SpanError, escape_xml_attr, escape_xml_text};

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
    #[serde(default)]
    pub only_minus: bool,
    #[serde(default)]
    pub upright_tokens: Vec<String>,
}

impl Default for MathFormatOptions {
    fn default() -> Self {
        Self {
            font: "Cambria Math".to_string(),
            fix_minus: false,
            normalize_sty: true,
            only_minus: false,
            upright_tokens: Vec::new(),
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
    #[serde(default)]
    pub runs_split: usize,
    pub minus_fixed: usize,
    #[serde(default)]
    pub ascii_minus_remaining: usize,
    #[serde(default)]
    pub warnings: Vec<String>,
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

fn check_rfonts_issue(
    e: &BytesStart<'_>,
    omml_xml: &str,
    ev_start: usize,
    ev_end: usize,
    skip_east_asia: bool,
    issues: &mut Vec<OmmlIssue>,
) {
    let bad = collect_non_cambria_fonts(e, skip_east_asia);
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

fn check_mt_text_issues(
    text: &str,
    mr_is_nor: bool,
    in_lin_frac: bool,
    issues: &mut Vec<OmmlIssue>,
) {
    if !mr_is_nor && !in_lin_frac && text.contains('/') {
        issues.push(OmmlIssue {
            code: "OMML001".to_string(),
            message: "slash '/' found inside <m:t>; use stacked <m:f> fraction instead".to_string(),
            snippet: text.to_string(),
        });
    }
    if !mr_is_nor && has_disallowed_ascii_minus(text) {
        issues.push(OmmlIssue {
            code: "OMML003".to_string(),
            message: "ASCII hyphen '-' found inside <m:t>; use Unicode minus '−' (U+2212) instead"
                .to_string(),
            snippet: text.to_string(),
        });
    }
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
                        check_rfonts_issue(
                            e,
                            omml_xml,
                            ev_start,
                            ev_end,
                            in_mr && mr_is_nor,
                            &mut issues,
                        );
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
                        check_rfonts_issue(
                            e,
                            omml_xml,
                            ev_start,
                            ev_end,
                            in_mr && mr_is_nor,
                            &mut issues,
                        );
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
                let text = e.xml10_content();
                let in_lin_frac = f_stack.last().is_some_and(|f| f.is_lin);
                check_mt_text_issues(&text, mr_is_nor, in_lin_frac, &mut issues);
            }
            Event::GeneralRef(ref e) if in_mt && fallback_depth == 0 && rpr_change_depth == 0 => {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    let in_lin_frac = f_stack.last().is_some_and(|f| f.is_lin);
                    check_mt_text_issues(&t, mr_is_nor, in_lin_frac, &mut issues);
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

const CHEMICAL_ELEMENTS_1: &[u8] = b"BCFHIKNOPSUWYV";
const CHEMICAL_ELEMENTS_2: &[&str] = &[
    "Ac", "Ag", "Al", "Am", "Ar", "As", "At", "Au", "Ba", "Be", "Bh", "Bi", "Bk", "Br", "Ca", "Cd",
    "Ce", "Cf", "Cl", "Cm", "Cn", "Co", "Cr", "Cs", "Cu", "Db", "Ds", "Dy", "Er", "Es", "Eu", "Fe",
    "Fl", "Fm", "Fr", "Ga", "Gd", "Ge", "He", "Hf", "Hg", "Ho", "Hs", "In", "Ir", "Kr", "La", "Li",
    "Lr", "Lu", "Lv", "Mc", "Md", "Mg", "Mn", "Mo", "Mt", "Na", "Nb", "Nd", "Ne", "Nh", "Ni", "No",
    "Np", "Og", "Os", "Pa", "Pb", "Pd", "Pm", "Po", "Pr", "Pt", "Pu", "Ra", "Rb", "Re", "Rf", "Rg",
    "Rh", "Rn", "Ru", "Sb", "Sc", "Se", "Sg", "Si", "Sm", "Sn", "Sr", "Ta", "Tb", "Tc", "Te", "Th",
    "Ti", "Tl", "Tm", "Ts", "Xe", "Yb", "Zn", "Zr",
];

const KNOWN_2LETTER_ROMAN_TOKENS: &[&str] = &[
    "ln", "lg", "tr", "Re", "Im", "Hz", "dB", "kW", "MW", "GW", "kJ", "MJ", "eV",
];

fn is_pure_plain_math_token(s: &str) -> bool {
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

fn is_chemical_formula(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !s.is_ascii() {
        return false;
    }
    let mut i = 0;
    let mut has_digit = false;
    while i < bytes.len() {
        if !bytes[i].is_ascii_uppercase() {
            return false;
        }
        if i + 1 < bytes.len() && bytes[i + 1].is_ascii_lowercase() {
            let sym = &s[i..i + 2];
            if CHEMICAL_ELEMENTS_2.binary_search(&sym).is_err() {
                return false;
            }
            i += 2;
        } else {
            if !CHEMICAL_ELEMENTS_1.contains(&bytes[i]) {
                return false;
            }
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    has_digit
}

fn should_be_plain_math_token(s: &str, in_sub: bool, extra_upright: &[String]) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    if extra_upright.iter().any(|tok| tok.trim() == trimmed) {
        return true;
    }
    if is_pure_plain_math_token(s) {
        return true;
    }
    if is_chemical_formula(trimmed) {
        return true;
    }
    if trimmed.len() >= 3 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        return true;
    }
    if KNOWN_2LETTER_ROMAN_TOKENS.contains(&trimmed) {
        return true;
    }
    if in_sub && trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_lowercase()) {
        return true;
    }
    false
}

fn is_math_split_delim(c: char) -> bool {
    matches!(c, '+' | '-' | '\u{2212}' | '=' | ',' | '(' | ')')
}

fn tokenize_math_run(text: &str) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        if is_math_split_delim(ch) {
            if start < idx {
                raw.push(text[start..idx].to_string());
            }
            let end = idx + ch.len_utf8();
            raw.push(text[idx..end].to_string());
            start = end;
        }
    }
    if start < text.len() {
        raw.push(text[start..].to_string());
    }
    // Merge whitespace-only slices into an adjacent segment so we never emit
    // standalone whitespace-only <m:r> runs.
    let mut merged: Vec<String> = Vec::with_capacity(raw.len());
    let mut pending_ws = String::new();
    for seg in raw {
        if seg.trim().is_empty() {
            if let Some(prev) = merged.last_mut() {
                prev.push_str(&seg);
            } else {
                pending_ws.push_str(&seg);
            }
        } else if !pending_ws.is_empty() {
            let mut combined = std::mem::take(&mut pending_ws);
            combined.push_str(&seg);
            merged.push(combined);
        } else {
            merged.push(seg);
        }
    }
    if !pending_ws.is_empty() {
        merged.push(pending_ws);
    }
    merged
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
    tag_start: usize,
    open_tag_end: usize,
    full_span: Option<ByteSpan>,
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
    fn new_open(tag_start: usize, open_tag_end: usize) -> Self {
        Self {
            tag_start,
            open_tag_end,
            ..Default::default()
        }
    }

    fn new_empty(span: ByteSpan) -> Self {
        Self {
            tag_start: span.start,
            full_span: Some(span),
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
    tag_start: usize,
    open_tag_end: usize,
    in_sub: bool,
    in_mrpr: bool,
    mrpr_empty_span: Option<ByteSpan>,
    mrpr_end_tag_start: Option<usize>,
    mrpr_after_end: Option<usize>,
    mrpr_post_sty_pos: Option<usize>,
    has_nor: bool,
    has_rpr_change: bool,
    has_complex_children: bool,
    open_sty: Option<(usize, Option<String>)>,
    sty_span: Option<(ByteSpan, Option<String>)>,
    in_wrpr: bool,
    wrpr: Option<WrprScan>,
    in_mt: bool,
    mt_count: usize,
    mt_text: String,
    mt_text_spans: Vec<(ByteSpan, usize)>,
}

impl MrScan {
    fn new(tag_start: usize, open_tag_end: usize, in_sub: bool) -> Self {
        Self {
            tag_start,
            open_tag_end,
            in_sub,
            in_mrpr: false,
            mrpr_empty_span: None,
            mrpr_end_tag_start: None,
            mrpr_after_end: None,
            mrpr_post_sty_pos: None,
            has_nor: false,
            has_rpr_change: false,
            has_complex_children: false,
            open_sty: None,
            sty_span: None,
            in_wrpr: false,
            wrpr: None,
            in_mt: false,
            mt_count: 0,
            mt_text: String::new(),
            mt_text_spans: Vec::new(),
        }
    }
}

fn desired_sty_for_token(
    token: &str,
    in_sub: bool,
    wrpr: Option<&WrprScan>,
    extra_upright: &[String],
) -> Option<&'static str> {
    let is_plain = should_be_plain_math_token(token, in_sub, extra_upright);
    if let Some(wrpr) = wrpr {
        if wrpr.has_bold && !wrpr.bold_off && wrpr.has_italic && !wrpr.italic_off {
            if is_plain { Some("b") } else { Some("bi") }
        } else if wrpr.has_bold && !wrpr.bold_off {
            Some("b")
        } else if wrpr.italic_off || is_plain {
            Some("p")
        } else {
            None
        }
    } else if is_plain {
        Some("p")
    } else {
        None
    }
}

fn build_upgraded_wrpr_xml(
    xml: &str,
    wrpr_opt: Option<&WrprScan>,
    target_font: &str,
    rep: &mut MathFormatReport,
) -> String {
    let rfonts = canonical_rfonts_xml(target_font);
    let Some(wrpr) = wrpr_opt else {
        rep.fonts_inserted += 1;
        return format!("<w:rPr>{rfonts}</w:rPr>");
    };
    let Some(full_span) = wrpr.full_span else {
        rep.fonts_inserted += 1;
        return format!("<w:rPr>{rfonts}</w:rPr>");
    };
    let mut sub_patches = PatchSet::new();
    let base = full_span.start;
    if !wrpr.rfonts_spans.is_empty() {
        for (span, matches) in &wrpr.rfonts_spans {
            if !*matches {
                sub_patches.replace(
                    ByteSpan {
                        start: span.start - base,
                        end: span.end - base,
                    },
                    rfonts.clone(),
                );
                rep.fonts_updated += 1;
            }
        }
    } else if let Some(empty_span) = wrpr.empty_span {
        sub_patches.replace(
            ByteSpan {
                start: empty_span.start - base,
                end: empty_span.end - base,
            },
            format!("<w:rPr>{rfonts}</w:rPr>"),
        );
        rep.fonts_inserted += 1;
    } else {
        let pos = wrpr.rstyle_end.unwrap_or(wrpr.open_tag_end) - base;
        sub_patches.insert_at(pos, rfonts);
        rep.fonts_inserted += 1;
    }
    let slice = &xml[full_span.start..full_span.end];
    if sub_patches.is_empty() {
        slice.to_string()
    } else {
        sub_patches
            .apply(slice)
            .unwrap_or_else(|_| slice.to_string())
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

fn handle_wrpr_tag(
    wrpr: &mut WrprScan,
    e: &BytesStart<'_>,
    ev_start: usize,
    ev_end: usize,
    is_empty: bool,
    target_font: &str,
    skip_east_asia: bool,
) {
    match e.name().as_ref() {
        "w:rStyle" if is_empty => {
            wrpr.rstyle_end = Some(ev_end);
        }
        "w:rFonts" => {
            let matches = rfonts_matches_target(e, target_font, skip_east_asia);
            if is_empty {
                wrpr.rfonts_spans.push((
                    ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    },
                    matches,
                ));
            } else {
                wrpr.open_rfonts = Some((ev_start, matches));
            }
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

struct TargetParaCursor {
    targets: Vec<(usize, ByteSpan)>,
    next_idx: usize,
    active: Vec<(usize, ByteSpan)>,
    #[cfg(test)]
    steps: usize,
}

impl TargetParaCursor {
    fn new(targets: &[(usize, ByteSpan)]) -> Self {
        let mut sorted = targets.to_vec();
        sorted.sort_unstable_by_key(|(idx, s)| (s.start, s.len(), *idx));
        Self {
            targets: sorted,
            next_idx: 0,
            active: Vec::new(),
            #[cfg(test)]
            steps: 0,
        }
    }

    fn resolve(
        &mut self,
        math_start: usize,
        current_p: Option<ParaFrame>,
        xml: &str,
    ) -> Option<usize> {
        #[cfg(test)]
        {
            self.steps += self.active.len();
        }
        self.active.retain(|(_, s)| math_start < s.end);
        while let Some(&(idx, span)) = self.targets.get(self.next_idx) {
            if span.start > math_start {
                break;
            }
            self.next_idx += 1;
            #[cfg(test)]
            {
                self.steps += 1;
            }
            if math_start < span.end {
                self.active.push((idx, span));
            }
        }
        #[cfg(test)]
        {
            self.steps += self.active.len();
        }
        let (matched_idx, matched_span) =
            self.active.iter().min_by_key(|(_, s)| s.len()).copied()?;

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
    let effective_fix_minus = opts.fix_minus || opts.only_minus;
    let effective_normalize_sty = opts.normalize_sty && !opts.only_minus;
    let normalize_fonts = !opts.only_minus;

    let mut target_cursor = target_paras.map(TargetParaCursor::new);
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
    let mut sub_sup_stack: Vec<bool> = Vec::new();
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
                    if let Some(mr) = cur_mr.as_mut() {
                        mr.has_rpr_change = true;
                    }
                    rpr_change_depth += 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    continue;
                }

                match qn.as_ref() {
                    "m:oMathPara" | "m:oMath" => {
                        if math_depth == 0 {
                            if let Some(cursor) = target_cursor.as_mut() {
                                active_math_para =
                                    cursor.resolve(ev_start, p_stack.last().copied(), xml);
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
                        "m:sub" if cur_mr.is_none() => {
                            sub_sup_stack.push(true);
                        }
                        "m:sup" if cur_mr.is_none() => {
                            sub_sup_stack.push(false);
                        }
                        "m:ctrlPr" if cur_mr.is_none() => {
                            cur_ctrl = Some(CtrlPrScan {
                                open_tag_end: ev_end,
                                in_wrpr: false,
                                wrpr: None,
                            });
                        }
                        "m:r" if cur_mr.is_none() => {
                            rep.runs_scanned += 1;
                            let in_sub = sub_sup_stack.last().copied().unwrap_or(false);
                            cur_mr = Some(MrScan::new(ev_start, ev_end, in_sub));
                        }
                        "m:rPr" if cur_mr.as_ref().is_some_and(|mr| !mr.in_wrpr && !mr.in_mt) => {
                            if let Some(mr) = cur_mr.as_mut() {
                                if mr.in_mrpr
                                    || mr.mrpr_empty_span.is_some()
                                    || mr.mrpr_after_end.is_some()
                                {
                                    mr.has_complex_children = true;
                                }
                                mr.in_mrpr = true;
                            }
                        }
                        "m:nor" if cur_mr.as_ref().is_some_and(|mr| mr.in_mrpr) => {
                            if let Some(mr) = cur_mr.as_mut()
                                && attr_is_on(e)
                            {
                                mr.has_nor = true;
                            }
                        }
                        "m:sty" if cur_mr.as_ref().is_some_and(|mr| mr.in_mrpr) => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.open_sty = Some((ev_start, extract_m_val(e)));
                            }
                        }
                        "m:brk" | "m:aln" if cur_mr.as_ref().is_some_and(|mr| mr.in_mrpr) => {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.has_complex_children = true;
                                if mr.mrpr_post_sty_pos.is_none() {
                                    mr.mrpr_post_sty_pos = Some(ev_start);
                                }
                            }
                        }
                        "w:rPr" if cur_mr.as_ref().is_some_and(|mr| !mr.in_mrpr && !mr.in_mt) => {
                            if let Some(mr) = cur_mr.as_mut() {
                                if mr.wrpr.is_some() {
                                    mr.has_complex_children = true;
                                } else {
                                    mr.in_wrpr = true;
                                    mr.wrpr = Some(WrprScan::new_open(ev_start, ev_end));
                                }
                            }
                        }
                        "w:rPr" if cur_mr.is_none() => {
                            if let Some(ctrl) = cur_ctrl.as_mut() {
                                ctrl.in_wrpr = true;
                                if ctrl.wrpr.is_none() {
                                    ctrl.wrpr = Some(WrprScan::new_open(ev_start, ev_end));
                                }
                            }
                        }
                        "m:t"
                            if cur_mr
                                .as_ref()
                                .is_some_and(|mr| !mr.in_mrpr && !mr.in_wrpr && !mr.in_mt) =>
                        {
                            if let Some(mr) = cur_mr.as_mut() {
                                mr.in_mt = true;
                                mr.mt_count += 1;
                            }
                        }
                        _ => {
                            if let Some(mr) = cur_mr.as_mut() {
                                if mr.in_wrpr
                                    && let Some(wrpr) = mr.wrpr.as_mut()
                                {
                                    handle_wrpr_tag(
                                        wrpr,
                                        e,
                                        ev_start,
                                        ev_end,
                                        false,
                                        target_font,
                                        mr.has_nor,
                                    );
                                } else {
                                    mr.has_complex_children = true;
                                }
                            } else if let Some(ctrl) = cur_ctrl.as_mut()
                                && ctrl.in_wrpr
                                && let Some(wrpr) = ctrl.wrpr.as_mut()
                            {
                                handle_wrpr_tag(
                                    wrpr,
                                    e,
                                    ev_start,
                                    ev_end,
                                    false,
                                    target_font,
                                    false,
                                );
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
                if e.name().as_ref() == "w:rPrChange" {
                    if let Some(mr) = cur_mr.as_mut() {
                        mr.has_rpr_change = true;
                    }
                    continue;
                }
                if rpr_change_depth > 0 || math_depth == 0 || !active_math_in_scope {
                    continue;
                }
                match e.name().as_ref() {
                    "m:ctrlPr" if cur_mr.is_none() => {
                        if normalize_fonts {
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
                    }
                    "m:rPr" if cur_mr.as_ref().is_some_and(|mr| !mr.in_wrpr && !mr.in_mt) => {
                        if let Some(mr) = cur_mr.as_mut() {
                            if mr.in_mrpr
                                || mr.mrpr_empty_span.is_some()
                                || mr.mrpr_after_end.is_some()
                            {
                                mr.has_complex_children = true;
                            } else {
                                mr.mrpr_empty_span = Some(ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                });
                                mr.mrpr_after_end = Some(ev_end);
                            }
                        }
                    }
                    "m:nor" if cur_mr.as_ref().is_some_and(|mr| mr.in_mrpr) => {
                        if let Some(mr) = cur_mr.as_mut()
                            && attr_is_on(e)
                        {
                            mr.has_nor = true;
                        }
                    }
                    "m:sty" if cur_mr.as_ref().is_some_and(|mr| mr.in_mrpr) => {
                        if let Some(mr) = cur_mr.as_mut() {
                            mr.sty_span = Some((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                extract_m_val(e),
                            ));
                        }
                    }
                    "m:brk" | "m:aln" if cur_mr.as_ref().is_some_and(|mr| mr.in_mrpr) => {
                        if let Some(mr) = cur_mr.as_mut() {
                            mr.has_complex_children = true;
                            if mr.mrpr_post_sty_pos.is_none() {
                                mr.mrpr_post_sty_pos = Some(ev_start);
                            }
                        }
                    }
                    "w:rPr" if cur_mr.as_ref().is_some_and(|mr| !mr.in_mrpr && !mr.in_mt) => {
                        let span = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        if let Some(mr) = cur_mr.as_mut() {
                            if mr.wrpr.is_some() {
                                mr.has_complex_children = true;
                            } else {
                                mr.wrpr = Some(WrprScan::new_empty(span));
                            }
                        }
                    }
                    "w:rPr" if cur_mr.is_none() => {
                        let span = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        if let Some(ctrl) = cur_ctrl.as_mut()
                            && ctrl.wrpr.is_none()
                        {
                            ctrl.wrpr = Some(WrprScan::new_empty(span));
                        }
                    }
                    "m:t"
                        if cur_mr
                            .as_ref()
                            .is_some_and(|mr| !mr.in_mrpr && !mr.in_wrpr && !mr.in_mt) =>
                    {
                        if let Some(mr) = cur_mr.as_mut() {
                            mr.mt_count += 1;
                        }
                    }
                    _ => {
                        if let Some(mr) = cur_mr.as_mut() {
                            if mr.in_wrpr
                                && let Some(wrpr) = mr.wrpr.as_mut()
                            {
                                handle_wrpr_tag(
                                    wrpr,
                                    e,
                                    ev_start,
                                    ev_end,
                                    true,
                                    target_font,
                                    mr.has_nor,
                                );
                            } else {
                                mr.has_complex_children = true;
                            }
                        } else if let Some(ctrl) = cur_ctrl.as_mut()
                            && ctrl.in_wrpr
                            && let Some(wrpr) = ctrl.wrpr.as_mut()
                        {
                            handle_wrpr_tag(wrpr, e, ev_start, ev_end, true, target_font, false);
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
                            sub_sup_stack.clear();
                            cur_ctrl = None;
                            cur_mr = None;
                        }
                    }
                    _ if math_depth > 0 && active_math_in_scope => match qn.as_ref() {
                        "m:sub" | "m:sup" if cur_mr.is_none() => {
                            sub_sup_stack.pop();
                        }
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
                                if let Some(wrpr) = mr.wrpr.as_mut()
                                    && wrpr.full_span.is_none()
                                {
                                    wrpr.full_span = Some(ByteSpan {
                                        start: wrpr.tag_start,
                                        end: ev_end,
                                    });
                                }
                            } else if let Some(ctrl) = cur_ctrl.as_mut() {
                                ctrl.in_wrpr = false;
                                if let Some(wrpr) = ctrl.wrpr.as_mut()
                                    && wrpr.full_span.is_none()
                                {
                                    wrpr.full_span = Some(ByteSpan {
                                        start: wrpr.tag_start,
                                        end: ev_end,
                                    });
                                }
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
                            if let Some(ctrl) = cur_ctrl.take()
                                && normalize_fonts
                            {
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
                                let can_split = effective_normalize_sty
                                    && !mr.has_nor
                                    && mr.sty_span.is_none()
                                    && !mr.has_rpr_change
                                    && !mr.has_complex_children
                                    && mr.mt_count == 1
                                    && !is_coordinate_pair_label(&mr.mt_text);
                                let split_segments = if can_split {
                                    let segs = tokenize_math_run(&mr.mt_text);
                                    let has_plain_alpha = segs.len() >= 2
                                        && segs.iter().any(|seg| {
                                            seg.chars().any(char::is_alphabetic)
                                                && should_be_plain_math_token(
                                                    seg,
                                                    mr.in_sub,
                                                    &opts.upright_tokens,
                                                )
                                        });
                                    if has_plain_alpha { Some(segs) } else { None }
                                } else {
                                    None
                                };

                                if let Some(segments) = split_segments {
                                    let mr_open_tag = &xml[mr.tag_start..mr.open_tag_end];
                                    let upgraded_wrpr = build_upgraded_wrpr_xml(
                                        xml,
                                        mr.wrpr.as_ref(),
                                        target_font,
                                        &mut rep,
                                    );
                                    let mut rebuilt = String::new();
                                    for seg in &segments {
                                        let seg_sty = desired_sty_for_token(
                                            seg,
                                            mr.in_sub,
                                            mr.wrpr.as_ref(),
                                            &opts.upright_tokens,
                                        );
                                        let seg_text = if effective_fix_minus && seg.contains('-') {
                                            rep.minus_fixed += seg.matches('-').count();
                                            seg.replace('-', "\u{2212}")
                                        } else {
                                            seg.clone()
                                        };
                                        rebuilt.push_str(mr_open_tag);
                                        if let Some(sty) = seg_sty {
                                            rebuilt.push_str(&format!(
                                                r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#
                                            ));
                                            rep.sty_normalized += 1;
                                        }
                                        rebuilt.push_str(&upgraded_wrpr);
                                        let escaped = escape_xml_text(&seg_text);
                                        if seg_text.starts_with(char::is_whitespace)
                                            || seg_text.ends_with(char::is_whitespace)
                                        {
                                            rebuilt.push_str(&format!(
                                                r#"<m:t xml:space="preserve">{escaped}</m:t>"#
                                            ));
                                        } else {
                                            rebuilt.push_str(&format!("<m:t>{escaped}</m:t>"));
                                        }
                                        rebuilt.push_str("</m:r>");
                                    }
                                    if !effective_fix_minus
                                        && has_disallowed_ascii_minus(&mr.mt_text)
                                    {
                                        let cnt: usize =
                                            mr.mt_text_spans.iter().map(|(_, c)| *c).sum();
                                        rep.ascii_minus_remaining += cnt;
                                    }
                                    patches.replace(
                                        ByteSpan {
                                            start: mr.tag_start,
                                            end: ev_end,
                                        },
                                        rebuilt,
                                    );
                                    rep.runs_split += 1;
                                } else {
                                    if normalize_fonts || effective_normalize_sty {
                                        let desired_sty: Option<&'static str> =
                                            if effective_normalize_sty
                                                && !mr.has_nor
                                                && mr.sty_span.is_none()
                                            {
                                                desired_sty_for_token(
                                                    &mr.mt_text,
                                                    mr.in_sub,
                                                    mr.wrpr.as_ref(),
                                                    &opts.upright_tokens,
                                                )
                                            } else {
                                                None
                                            };

                                        let rfonts = canonical_rfonts_xml(target_font);
                                        match (
                                            mr.mrpr_empty_span,
                                            mr.mrpr_after_end,
                                            mr.wrpr.as_ref(),
                                        ) {
                                            (None, None, None) => {
                                                let mut ins = String::new();
                                                if let Some(sty) = desired_sty {
                                                    ins.push_str(&format!(
                                                        r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#
                                                    ));
                                                    rep.sty_normalized += 1;
                                                }
                                                if normalize_fonts {
                                                    ins.push_str(&format!(
                                                        "<w:rPr>{rfonts}</w:rPr>"
                                                    ));
                                                    rep.fonts_inserted += 1;
                                                }
                                                if !ins.is_empty() {
                                                    patches.insert_at(mr.open_tag_end, ins);
                                                }
                                            }
                                            (None, None, Some(wrpr)) => {
                                                if let Some(sty) = desired_sty {
                                                    patches.insert_at(
                                                        mr.open_tag_end,
                                                        format!(
                                                            r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#
                                                        ),
                                                    );
                                                    rep.sty_normalized += 1;
                                                }
                                                if normalize_fonts {
                                                    process_wrpr(
                                                        wrpr,
                                                        target_font,
                                                        &mut patches,
                                                        &mut rep,
                                                    );
                                                }
                                            }
                                            (Some(mrpr_span), _, None) => {
                                                if let Some(sty) = desired_sty {
                                                    let font_xml = if normalize_fonts {
                                                        rep.fonts_inserted += 1;
                                                        format!("<w:rPr>{rfonts}</w:rPr>")
                                                    } else {
                                                        String::new()
                                                    };
                                                    patches.replace(
                                                        mrpr_span,
                                                        format!(
                                                            r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>{font_xml}"#
                                                        ),
                                                    );
                                                    rep.sty_normalized += 1;
                                                } else if normalize_fonts {
                                                    patches.insert_at(
                                                        mrpr_span.end,
                                                        format!("<w:rPr>{rfonts}</w:rPr>"),
                                                    );
                                                    rep.fonts_inserted += 1;
                                                }
                                            }
                                            (Some(mrpr_span), _, Some(wrpr)) => {
                                                if let Some(sty) = desired_sty {
                                                    patches.replace(
                                                        mrpr_span,
                                                        format!(
                                                            r#"<m:rPr><m:sty m:val="{sty}"/></m:rPr>"#
                                                        ),
                                                    );
                                                    rep.sty_normalized += 1;
                                                }
                                                if normalize_fonts {
                                                    process_wrpr(
                                                        wrpr,
                                                        target_font,
                                                        &mut patches,
                                                        &mut rep,
                                                    );
                                                }
                                            }
                                            (None, Some(after_mrpr), wrpr_opt) => {
                                                if let Some((span, cur_val)) = mr.sty_span.as_ref()
                                                {
                                                    if effective_normalize_sty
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
                                                    let pos =
                                                        mr.mrpr_post_sty_pos.unwrap_or(end_mrpr);
                                                    patches.insert_at(
                                                        pos,
                                                        format!(r#"<m:sty m:val="{sty}"/>"#),
                                                    );
                                                    rep.sty_normalized += 1;
                                                }
                                                if normalize_fonts {
                                                    if let Some(wrpr) = wrpr_opt {
                                                        process_wrpr(
                                                            wrpr,
                                                            target_font,
                                                            &mut patches,
                                                            &mut rep,
                                                        );
                                                    } else {
                                                        patches.insert_at(
                                                            after_mrpr,
                                                            format!("<w:rPr>{rfonts}</w:rPr>"),
                                                        );
                                                        rep.fonts_inserted += 1;
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if !mr.has_nor && has_disallowed_ascii_minus(&mr.mt_text) {
                                        if effective_fix_minus {
                                            for (span, minus_cnt) in &mr.mt_text_spans {
                                                let raw_slice = &xml[span.start..span.end];
                                                let fixed = if raw_slice.contains('-') {
                                                    raw_slice.replace('-', "\u{2212}")
                                                } else {
                                                    "\u{2212}".to_string()
                                                };
                                                patches.replace(*span, fixed);
                                                rep.minus_fixed += *minus_cnt;
                                            }
                                        } else {
                                            let cnt: usize =
                                                mr.mt_text_spans.iter().map(|(_, c)| *c).sum();
                                            rep.ascii_minus_remaining += cnt;
                                        }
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
            Event::Comment(_) | Event::CData(_) | Event::PI(_)
                if fallback_depth == 0
                    && rpr_change_depth == 0
                    && math_depth > 0
                    && active_math_in_scope =>
            {
                if let Some(mr) = cur_mr.as_mut() {
                    mr.has_complex_children = true;
                }
            }
            _ => {}
        }
    }

    if rep.ascii_minus_remaining > 0 {
        rep.warnings.push(format!(
            "{} ASCII hyphen '-' character(s) (OMML003) remain inside math <m:t> runs because `fix_minus` is false; pass `--fix-minus` (or `--fix-minus --only-minus` to preserve existing <m:sty>/font tags) in CLI, or `fix_minus: true` / `only_minus: true` in MCP, to convert them to Unicode minus '−' (U+2212)",
            rep.ascii_minus_remaining
        ));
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
            ..Default::default()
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
            ..Default::default()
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

    #[test]
    fn roman_identifiers_subscripts_and_upright_tokens() {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath>"#,
            r#"<m:r><m:t>TOA</m:t></m:r>"#,
            r#"<m:r><m:t>CO2</m:t></m:r>"#,
            r#"<m:r><m:t>O2</m:t></m:r>"#,
            r#"<m:r><m:t>O3</m:t></m:r>"#,
            r#"<m:r><m:t>N2</m:t></m:r>"#,
            r#"<m:r><m:t>Na2</m:t></m:r>"#,
            r#"<m:r><m:t>sin</m:t></m:r>"#,
            r#"<m:r><m:t>net</m:t></m:r>"#,
            r#"<m:r><m:t>eff</m:t></m:r>"#,
            r#"<m:r><m:t>ln</m:t></m:r>"#,
            r#"<m:r><m:t>Re</m:t></m:r>"#,
            r#"<m:r><m:t>x</m:t></m:r>"#,
            r#"<m:r><m:t>O</m:t></m:r>"#,
            r#"<m:r><m:t>c</m:t></m:r>"#,
            r#"<m:sSub><m:e><m:r><m:t>F</m:t></m:r></m:e><m:sub><m:r><m:t>O</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>F</m:t></m:r></m:e><m:sub><m:r><m:t>A</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>T</m:t></m:r></m:e><m:sub><m:r><m:t>S</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>a</m:t></m:r></m:e><m:sub><m:r><m:t>I</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>a</m:t></m:r></m:e><m:sub><m:r><m:t>i</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>Q</m:t></m:r></m:e><m:sub><m:r><m:t>ab</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSubSup><m:e><m:r><m:t>Q</m:t></m:r></m:e><m:sub><m:r><m:t>E</m:t></m:r></m:sub><m:sup><m:r><m:t>S</m:t></m:r></m:sup></m:sSubSup>"#,
            r#"</m:oMath></w:p></w:body></w:document>"#,
        );

        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            upright_tokens: vec!["c".to_string(), "O".to_string(), "A".to_string()],
            ..Default::default()
        };
        let (updated, rep) = normalize_omml_xml(xml, &opts).unwrap();

        for tok in [
            "TOA", "CO2", "O2", "O3", "N2", "Na2", "sin", "net", "eff", "ln", "Re", "c", "ab",
        ] {
            assert!(
                updated.contains(&format!(
                    r#"<m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{tok}</m:t>"#
                )),
                "expected upright sty for {tok}: {updated}"
            );
        }
        // Single letter `x` remains italic (no <m:sty>).
        assert!(updated.contains(
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>x</m:t></m:r>"#
        ));
        // Tokens listed in `upright_tokens` (O, A) get upright sty in subscripts, while un-listed single-letter subscripts (S, E, I, i) remain italic.
        for sub_tok in ["O", "A"] {
            assert!(
                updated.contains(&format!(
                    r#"<m:sub><m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{sub_tok}</m:t></m:r></m:sub>"#
                )),
                "expected upright subscript for {sub_tok}: {updated}"
            );
        }
        for sub_tok in ["S", "E", "I", "i"] {
            assert!(updated.contains(&format!(
                r#"<m:sub><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{sub_tok}</m:t></m:r></m:sub>"#
            )));
        }
        // Inside <m:sup>, single uppercase `S` remains italic.
        assert!(updated.contains(
            r#"<m:sup><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>S</m:t></m:r></m:sup>"#
        ));
        assert!(rep.warnings.is_empty());
        assert!(lint_omml(&updated).is_empty());

        let (updated2, rep2) = normalize_omml_xml(&updated, &opts).unwrap();
        assert_eq!(updated2, updated);
        assert_eq!(rep2.total_patches, 0);
    }

    #[test]
    fn splits_merged_operator_identifier_runs_and_preserves_wrpr_children() {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath>"#,
            r#"<m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:color w:val="FF0000"/><w:sz w:val="24"/></w:rPr><m:t>x+TOA-eff</m:t></m:r>"#,
            r#"<m:r><m:t>+TOA+eff</m:t></m:r>"#,
            r#"<m:r><m:t>lat-p</m:t></m:r>"#,
            r#"<m:r><m:t>φ-p</m:t></m:r>"#,
            r#"</m:oMath></w:p></w:body></w:document>"#,
        );

        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            ..Default::default()
        };
        let (updated, rep) = normalize_omml_xml(xml, &opts).unwrap();
        assert_eq!(rep.runs_split, 2);
        assert_eq!(rep.minus_fixed, 1);
        assert_eq!(rep.ascii_minus_remaining, 0);
        assert!(rep.warnings.is_empty());

        // Merged `x+TOA-eff` splits into italic `x` and upright `+`, `TOA`, `−`, `eff`,
        // preserving `<w:color>` and `<w:sz>` while upgrading `<w:rFonts>`.
        let expected_wrpr = r#"<w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/><w:color w:val="FF0000"/><w:sz w:val="24"/></w:rPr>"#;
        assert!(updated.contains(&format!(r#"<m:r>{expected_wrpr}<m:t>x</m:t></m:r>"#)));
        assert!(updated.contains(&format!(
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr>{expected_wrpr}<m:t>+</m:t></m:r>"#
        )));
        assert!(updated.contains(&format!(
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr>{expected_wrpr}<m:t>TOA</m:t></m:r>"#
        )));
        assert!(updated.contains(&format!(
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr>{expected_wrpr}<m:t>−</m:t></m:r>"#
        )));
        assert!(updated.contains(&format!(
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr>{expected_wrpr}<m:t>eff</m:t></m:r>"#
        )));
        // Coordinate pairs remain unsplit and keep ASCII hyphen.
        assert!(updated.contains("<m:t>lat-p</m:t>"));
        assert!(updated.contains("<m:t>φ-p</m:t>"));
        assert!(lint_omml(&updated).is_empty(), "{:?}", lint_omml(&updated));

        // Second pass must be a 0-patch no-op.
        let (updated2, rep2) = normalize_omml_xml(&updated, &opts).unwrap();
        assert_eq!(updated2, updated);
        assert_eq!(rep2.total_patches, 0);
        assert_eq!(rep2.runs_split, 0);
    }

    #[test]
    fn warns_when_fix_minus_false_and_omml003_remains() {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p>"#,
            r#"<m:oMath>"#,
            r#"<m:r><m:t>x+TOA-eff</m:t></m:r>"#,
            r#"<m:r><m:t>-1</m:t></m:r>"#,
            r#"<m:r><m:t>lat-p</m:t></m:r>"#,
            r#"<m:r><m:t>φ-p</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:nor/></m:rPr><m:t>multi-model</m:t></m:r>"#,
            r#"</m:oMath>"#,
            r#"<mc:Fallback><m:oMath><m:r><m:t>a-b</m:t></m:r></m:oMath></mc:Fallback>"#,
            r#"</w:p></w:body></w:document>"#,
        );

        let opts = MathFormatOptions::default(); // fix_minus: false
        let (updated, rep) = normalize_omml_xml(xml, &opts).unwrap();
        assert_eq!(rep.runs_split, 1);
        assert_eq!(rep.minus_fixed, 0);
        assert_eq!(rep.ascii_minus_remaining, 2); // `x+TOA-eff` and `-1`; skips lat-p, φ-p, multi-model, Fallback
        assert_eq!(rep.warnings.len(), 1);
        assert!(
            rep.warnings[0].contains("--fix-minus"),
            "{:?}",
            rep.warnings
        );
        assert!(rep.warnings[0].contains("OMML003"), "{:?}", rep.warnings);

        // Second pass with fix_minus=false is 0-patch idempotent and still warns.
        let (updated2, rep2) = normalize_omml_xml(&updated, &opts).unwrap();
        assert_eq!(updated2, updated);
        assert_eq!(rep2.total_patches, 0);
        assert_eq!(rep2.ascii_minus_remaining, 2);
        assert_eq!(rep2.warnings.len(), 1);
    }

    #[test]
    fn preserves_italic_products_and_single_letter_subscripts_and_supports_only_minus() {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath>"#,
            r#"<m:r><m:t>LP</m:t></m:r>"#,
            r#"<m:r><m:t>=</m:t></m:r>"#,
            r#"<m:r><m:t>Q</m:t></m:r>"#,
            r#"<m:r><m:t>+</m:t></m:r>"#,
            r#"<m:r><m:t>H</m:t></m:r>"#,
            r#"<m:r><m:t>LE</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>≈</m:t></m:r>"#,
            r#"<m:r><m:t>LH</m:t></m:r>"#,
            r#"<m:r><m:t>Δ</m:t></m:r>"#,
            r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>v</m:t></m:r><m:r><m:t>'</m:t></m:r><m:r><m:t>T</m:t></m:r><m:r><m:t>'</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>v'T'</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>Q</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:r><m:t>x-y</m:t></m:r>"#,
            r#"</m:oMath></w:p></w:body></w:document>"#,
        );

        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            only_minus: false,
            upright_tokens: Vec::new(),
        };
        let (updated, rep) = normalize_omml_xml(xml, &opts).unwrap();
        assert_eq!(rep.minus_fixed, 1);

        // Multi-letter uppercase variable products (LP, LE, LH) stay italic (no <m:sty m:val="p"/>).
        for var_prod in ["LP", "LE", "LH", "Q", "H"] {
            assert!(
                updated.contains(&format!(
                    r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{var_prod}</m:t></m:r>"#
                )),
                "expected {var_prod} to remain italic: {updated}"
            );
        }
        // Operators `=` and `+` still get upright <m:sty m:val="p"/>.
        for op in ["=", "+"] {
            assert!(updated.contains(&format!(
                r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{op}</m:t></m:r>"#
            )));
        }
        // Single-letter variable subscripts `T`, `Q`, and `v'T'` stay italic.
        assert!(updated.contains(
            r#"<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>T</m:t></m:r>"#
        ));
        assert!(updated.contains(
            r#"<m:sub><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>v'T'</m:t></m:r></m:sub>"#
        ));
        assert!(updated.contains(
            r#"<m:sub><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>Q</m:t></m:r></m:sub>"#
        ));
        assert!(updated.contains("<m:t>x\u{2212}y</m:t>"));

        // Now verify `only_minus: true`: converts `-` -> `−` strictly without mutating `<m:sty>` or `<w:rFonts>`.
        let only_minus_xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p><m:oMath>"#,
            r#"<m:r><m:rPr><m:sty m:val="plain"/></m:rPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>sin</m:t></m:r>"#,
            r#"<m:r><m:t>x - sin</m:t></m:r>"#,
            r#"<m:r><m:t>-1</m:t></m:r>"#,
            r#"<m:r><m:t>lat-p</m:t></m:r>"#,
            r#"</m:oMath></w:p></w:body></w:document>"#,
        );
        let om_opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            only_minus: true,
            upright_tokens: vec!["x".to_string()],
        };
        let (om_updated, om_rep) = normalize_omml_xml(only_minus_xml, &om_opts).unwrap();
        assert_eq!(om_rep.minus_fixed, 2);
        assert_eq!(om_rep.sty_normalized, 0);
        assert_eq!(om_rep.fonts_updated, 0);
        assert_eq!(om_rep.fonts_inserted, 0);
        assert_eq!(om_rep.runs_split, 0);
        assert_eq!(om_rep.total_patches, 2);
        assert!(om_updated.contains(r#"<m:sty m:val="plain"/>"#));
        assert!(om_updated.contains(r#"w:ascii="Times New Roman""#));
        assert!(om_updated.contains("<m:t>x \u{2212} sin</m:t>"));
        assert!(om_updated.contains("<m:t>\u{2212}1</m:t>"));
        assert!(om_updated.contains("<m:t>lat-p</m:t>"));
    }

    #[test]
    fn target_para_cursor_excludes_nested_paragraph_when_only_outer_targeted() {
        let xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><m:oMath><m:r><m:t>a-b</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:pict><w:txbxContent><w:p><m:oMath><m:r><m:t>c-d</m:t></m:r></m:oMath></w:p></w:txbxContent></w:pict></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let outer_start = xml.find("<w:p>").unwrap();
        let outer_end = xml.rfind("</w:p>").unwrap() + "</w:p>".len();
        let inner_start = xml[outer_start + 5..].find("<w:p>").unwrap() + outer_start + 5;
        let inner_end = xml[inner_start..].find("</w:p>").unwrap() + inner_start + "</w:p>".len();

        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            ..Default::default()
        };

        // Only outer <w:p> targeted: outer math is normalized, nested textbox <w:p> math is excluded.
        let outer_only = [(
            0,
            ByteSpan {
                start: outer_start,
                end: outer_end,
            },
        )];
        let (updated_outer, rep_outer) =
            normalize_omml_xml_in_spans(xml, &opts, Some(&outer_only)).unwrap();
        assert_eq!(rep_outer.math_blocks_scanned, 1);
        assert_eq!(rep_outer.patched_paras, vec![0]);
        assert!(updated_outer.contains("<m:t>a\u{2212}b</m:t>"));
        assert!(updated_outer.contains("<m:t>c-d</m:t>"));

        // Both outer and inner <w:p> targeted (in unsorted order): shortest containing span wins.
        let both_unsorted = [
            (
                1,
                ByteSpan {
                    start: inner_start,
                    end: inner_end,
                },
            ),
            (
                0,
                ByteSpan {
                    start: outer_start,
                    end: outer_end,
                },
            ),
        ];
        let (updated_both, rep_both) =
            normalize_omml_xml_in_spans(xml, &opts, Some(&both_unsorted)).unwrap();
        assert_eq!(rep_both.math_blocks_scanned, 2);
        assert_eq!(rep_both.patched_paras, vec![0, 1]);
        assert!(updated_both.contains("<m:t>a\u{2212}b</m:t>"));
        assert!(updated_both.contains("<m:t>c\u{2212}d</m:t>"));
    }

    #[test]
    fn target_para_cursor_handles_overlapping_empty_and_unsorted_spans() {
        let xml = "x".repeat(120);
        // Unsorted input with overlapping non-nested spans, equal-length tie-breaking, and empty spans.
        let targets = [
            (2, ByteSpan { start: 30, end: 80 }), // len 50
            (9, ByteSpan { start: 20, end: 20 }), // empty span (skipped)
            (1, ByteSpan { start: 20, end: 40 }), // len 20
            (0, ByteSpan { start: 10, end: 50 }), // len 40
            (
                7,
                ByteSpan {
                    start: 90,
                    end: 110,
                },
            ), // len 20 (tie on start & len with idx 4)
            (
                4,
                ByteSpan {
                    start: 90,
                    end: 110,
                },
            ), // len 20 (smaller idx wins tie)
            (
                8,
                ByteSpan {
                    start: 95,
                    end: 115,
                },
            ), // len 20 (earlier start wins tie at 100)
        ];
        let mut cursor = TargetParaCursor::new(&targets);

        assert_eq!(cursor.resolve(5, None, &xml), None);
        assert_eq!(cursor.resolve(15, None, &xml), Some(0));
        // Empty span [20, 20) is ignored; shortest active is [20, 40) -> idx 1.
        assert_eq!(cursor.resolve(20, None, &xml), Some(1));
        assert_eq!(cursor.resolve(35, None, &xml), Some(1));
        // [20, 40) expired even though [30, 80) was pushed after it; [10, 50) (len 40) < [30, 80) (len 50).
        assert_eq!(cursor.resolve(45, None, &xml), Some(0));
        // [10, 50) expired; only [30, 80) remains.
        assert_eq!(cursor.resolve(60, None, &xml), Some(2));
        // All prior spans expired.
        assert_eq!(cursor.resolve(85, None, &xml), None);
        // Tie-breaking: (start=90, len=20, idx=4) precedes (90, 20, 7) and (95, 20, 8).
        assert_eq!(cursor.resolve(100, None, &xml), Some(4));
        // [90, 110) expired; [95, 115) remains.
        assert_eq!(cursor.resolve(112, None, &xml), Some(8));
        assert_eq!(cursor.resolve(115, None, &xml), None);
    }

    #[test]
    fn normalize_omml_xml_in_spans_scales_linearly_on_large_synthetic_doc() {
        const N: usize = 4_000;
        let (xml, targets) = build_synthetic_equation_doc(N);
        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            ..Default::default()
        };

        let (_, rep) = normalize_omml_xml_in_spans(&xml, &opts, Some(&targets)).unwrap();
        assert_eq!(rep.math_blocks_scanned, N);
        assert_eq!(rep.patched_paras.len(), N);
        assert_eq!(rep.patched_paras, (0..N).collect::<Vec<_>>());

        // Verify TargetParaCursor lookup step count stays O(P + M) rather than O(P * M).
        let mut cursor = TargetParaCursor::new(&targets);
        for (idx, span) in &targets {
            let math_start = span.start + "<w:p>".len();
            let resolved = cursor.resolve(
                math_start,
                Some(ParaFrame {
                    index: *idx,
                    start: span.start,
                }),
                &xml,
            );
            assert_eq!(resolved, Some(*idx));
        }
        assert!(
            cursor.steps <= 4 * N,
            "expected linear O(P + M) lookup steps (<= {}), got {}",
            4 * N,
            cursor.steps
        );
    }

    fn build_synthetic_equation_doc(para_count: usize) -> (String, Vec<(usize, ByteSpan)>) {
        let header = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#;
        let footer = "</w:body></w:document>";
        let para_xml = r#"<w:p><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>x-1</m:t></m:r></m:oMath></w:p>"#;
        let mut xml =
            String::with_capacity(header.len() + footer.len() + para_count * para_xml.len());
        xml.push_str(header);
        let mut targets = Vec::with_capacity(para_count);
        for idx in 0..para_count {
            let start = xml.len();
            xml.push_str(para_xml);
            let end = xml.len();
            targets.push((idx, ByteSpan { start, end }));
        }
        xml.push_str(footer);
        (xml, targets)
    }

    #[test]
    #[ignore = "manual release-mode scaling benchmark for normalize_omml_xml_in_spans"]
    fn bench_normalize_omml_xml_in_spans_scaling() {
        let opts = MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            ..Default::default()
        };
        let (xml_2k, targets_2k) = build_synthetic_equation_doc(2_000);
        let (xml_8k, targets_8k) = build_synthetic_equation_doc(8_000);

        // Warmup
        let _ = normalize_omml_xml_in_spans(&xml_2k, &opts, Some(&targets_2k)).unwrap();

        let t0 = std::time::Instant::now();
        let (_, rep_2k) = normalize_omml_xml_in_spans(&xml_2k, &opts, Some(&targets_2k)).unwrap();
        let d_2k = t0.elapsed();

        let t1 = std::time::Instant::now();
        let (_, rep_8k) = normalize_omml_xml_in_spans(&xml_8k, &opts, Some(&targets_8k)).unwrap();
        let d_8k = t1.elapsed();

        assert_eq!(rep_2k.patched_paras.len(), 2_000);
        assert_eq!(rep_8k.patched_paras.len(), 8_000);

        let ms_2k = d_2k.as_secs_f64() * 1_000.0;
        let ms_8k = d_8k.as_secs_f64() * 1_000.0;
        let ratio = ms_8k / ms_2k;
        println!(
            "normalize_omml_xml_in_spans scaling: N=2000: {ms_2k:.2} ms, N=8000: {ms_8k:.2} ms, 4x ratio: {ratio:.2}x"
        );
    }
}
