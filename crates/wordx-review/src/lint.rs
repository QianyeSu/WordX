use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_cite::{
    BalancedFieldSpanIndex, RunPiece, ScannedSupParagraph, SuperscriptIssueKind,
    evaluate_superscript_findings_from_runs, validate_citations,
};
use wordx_span::{ByteSpan, DocumentIndex};

/// Thread-local counters tracking full-document, styles, and per-paragraph `<w:pPr>` XML scans
/// performed during lint runs (used by regression tests).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LintScanCounts {
    pub doc_xml_scans: usize,
    pub styles_xml_scans: usize,
    pub inline_para_ppr_scans: usize,
}

thread_local! {
    static LINT_DOC_XML_SCANS: Cell<usize> = const { Cell::new(0) };
    static LINT_STYLES_XML_SCANS: Cell<usize> = const { Cell::new(0) };
    static LINT_INLINE_PARA_PPR_SCANS: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn record_doc_xml_scan() {
    LINT_DOC_XML_SCANS.with(|c| c.set(c.get() + 1));
}

pub(crate) fn record_styles_xml_scan() {
    LINT_STYLES_XML_SCANS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn record_inline_para_ppr_scan() {
    LINT_INLINE_PARA_PPR_SCANS.with(|c| c.set(c.get() + 1));
}

/// Resets the thread-local lint XML scan counters to zero.
#[doc(hidden)]
pub fn reset_lint_scan_counters() {
    LINT_DOC_XML_SCANS.with(|c| c.set(0));
    LINT_STYLES_XML_SCANS.with(|c| c.set(0));
    LINT_INLINE_PARA_PPR_SCANS.with(|c| c.set(0));
}

/// Returns the current thread-local lint XML scan counts.
#[doc(hidden)]
pub fn lint_scan_counters() -> LintScanCounts {
    LintScanCounts {
        doc_xml_scans: LINT_DOC_XML_SCANS.with(Cell::get),
        styles_xml_scans: LINT_STYLES_XML_SCANS.with(Cell::get),
        inline_para_ppr_scans: LINT_INLINE_PARA_PPR_SCANS.with(Cell::get),
    }
}

/// Linting strictness profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintProfile {
    General,
    Academic,
    Nature,
    Submission,
}

/// Severity of a lint finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintSeverity {
    Error,
    Warning,
}

/// A single lint finding in `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LintIssue {
    pub code: String,
    pub severity: LintSeverity,
    pub para_idx: Option<usize>,
    pub message: String,
    pub snippet: String,
}

/// Per-font summary extracted from `w:rFonts` declarations across document/styles XML.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontUsage {
    pub name: String,
    pub slots: Vec<String>,
    pub occurrences: usize,
    pub os_specific: bool,
    pub reason: Option<String>,
}

/// Cross-platform font portability audit across `word/document.xml` and optional `word/styles.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontAuditReport {
    pub fonts: Vec<FontUsage>,
    pub drift_warnings: Vec<LintIssue>,
    pub portable_only: bool,
}

#[derive(Clone, Default)]
struct FontAccum {
    slots: BTreeSet<String>,
    occurrences: usize,
    first_para_idx: Option<usize>,
    first_snippet: String,
}

fn is_portable_latin_font(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "times new roman"
            | "arial"
            | "courier new"
            | "georgia"
            | "verdana"
            | "trebuchet ms"
            | "times"
            | "helvetica"
            | "courier"
            | "symbol"
            | "wingdings"
            | "cambria math"
    ) || lower.starts_with("dejavu")
        || lower.starts_with("liberation")
        || lower.starts_with("noto")
}

fn classify_os_specific_font(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if is_portable_latin_font(trimmed) {
        return None;
    }
    match lower.as_str() {
        "calibri" | "calibri light" | "cambria" | "candara" | "consolas" | "constantia"
        | "corbel" | "aptos" | "aptos display" | "aptos serif" | "aptos mono" | "segoe ui"
        | "segoe print" | "segoe script" | "tahoma" | "meiryo" | "yu gothic" | "yu mincho"
        | "ms gothic" | "ms mincho" | "malgun gothic" | "microsoft yahei"
        | "microsoft yahei ui" | "microsoft jhenghei" | "dengxian" => {
            Some("Windows/Office-specific font may drift on macOS/Linux")
        }
        "微软雅黑" | "等线" | "新宋体" => {
            Some("Windows-specific CJK font may drift on macOS/Linux")
        }
        "pingfang sc"
        | "pingfang tc"
        | "pingfang hk"
        | "hiragino sans"
        | "hiragino sans gb"
        | "hiragino kaku gothic pro"
        | "sf pro"
        | "sf pro text"
        | "sf pro display"
        | "sf mono"
        | "san francisco"
        | "apple color emoji"
        | "menlo"
        | "monaco"
        | "avenir"
        | "avenir next"
        | "lucida grande"
        | "geneva"
        | "heiti sc"
        | "stheiti"
        | "songti sc"
        | "kaiti sc" => Some("macOS-specific font may drift on Windows/Linux"),
        _ => None,
    }
}

#[derive(Clone, Default)]
struct CjkLayoutStats {
    total_cjk_chars: usize,
    has_doc_grid: bool,
    cjk_runs_missing_east_asia: usize,
    first_missing_para: Option<usize>,
    first_missing_snippet: String,
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn scan_rfonts(xml: &str, is_doc: bool, acc: &mut BTreeMap<String, FontAccum>) {
    let mut dummy_issues = Vec::new();
    scan_xml_spacing_and_rfonts(xml, is_doc, false, &mut dummy_issues, acc, None);
}

#[allow(clippy::too_many_arguments)]
fn handle_wt_text(
    t: &str,
    check_spacing: bool,
    has_preserve: bool,
    is_doc: bool,
    ppr_depth: usize,
    math_depth: usize,
    del_depth: usize,
    in_run: bool,
    run_has_east_asia: bool,
    p_stack: &[usize],
    issues: &mut Vec<LintIssue>,
    cjk: Option<&mut CjkLayoutStats>,
) {
    let is_xml_ws = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    if check_spacing && !has_preserve && (t.starts_with(is_xml_ws) || t.ends_with(is_xml_ws)) {
        issues.push(LintIssue {
            code: "W001".to_string(),
            severity: LintSeverity::Warning,
            para_idx: p_stack.last().copied(),
            message: "<w:t> has boundary whitespace without xml:space=\"preserve\"".to_string(),
            snippet: t.chars().take(60).collect(),
        });
    }
    if is_doc && ppr_depth == 0 && math_depth == 0 && del_depth == 0 {
        if let Some(st) = cjk {
            let n_cjk = t.chars().filter(|&c| is_cjk_char(c)).count();
            if n_cjk > 0 {
                st.total_cjk_chars += n_cjk;
                if in_run && !run_has_east_asia {
                    st.cjk_runs_missing_east_asia += 1;
                    if st.first_missing_snippet.is_empty() {
                        st.first_missing_para = p_stack.last().copied();
                        st.first_missing_snippet = t.chars().take(60).collect();
                    }
                }
            }
        }
    }
}

struct PendingRunScan {
    para_idx: Option<usize>,
    has_east_asia: bool,
    has_visible_content: bool,
    rfonts_entries: Vec<Vec<(&'static str, String)>>,
}

fn scan_xml_spacing_and_rfonts(
    xml: &str,
    is_doc: bool,
    check_spacing: bool,
    issues: &mut Vec<LintIssue>,
    acc: &mut BTreeMap<String, FontAccum>,
    mut cjk: Option<&mut CjkLayoutStats>,
) {
    if is_doc {
        record_doc_xml_scan();
    } else {
        record_styles_xml_scan();
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut fallback_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut math_depth = 0usize;
    let mut del_depth = 0usize;
    let mut pr_change_depth = 0usize;
    let mut sect_pr_change_depth = 0usize;
    let mut run_stack: Vec<PendingRunScan> = Vec::new();
    let mut in_wt = false;
    let mut has_preserve = false;
    let mut wt_buf = String::new();
    let mut in_del_text = false;
    let mut del_text_buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:pPrChange" | "w:rPrChange" => pr_change_depth += 1,
                    "w:sectPrChange" => sect_pr_change_depth += 1,
                    "w:p" if is_doc => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    "w:pPr" if !p_stack.is_empty() && pr_change_depth == 0 => ppr_depth += 1,
                    "m:oMath" | "m:oMathPara" => math_depth += 1,
                    "w:del" | "w:moveFrom" if ppr_depth == 0 => del_depth += 1,
                    "w:r" if is_doc && ppr_depth == 0 && math_depth == 0 => {
                        run_stack.push(PendingRunScan {
                            para_idx: p_stack.last().copied(),
                            has_east_asia: false,
                            has_visible_content: false,
                            rfonts_entries: Vec::new(),
                        });
                    }
                    "w:docGrid" if sect_pr_change_depth == 0 => {
                        if let Some(st) = cjk.as_deref_mut() {
                            st.has_doc_grid = true;
                        }
                    }
                    "w:rFonts" if pr_change_depth == 0 => {
                        handle_rfonts_event(
                            e,
                            is_doc,
                            ppr_depth == 0 && math_depth == 0,
                            &p_stack,
                            &mut run_stack,
                            acc,
                        );
                    }
                    "w:t" if check_spacing || is_doc => {
                        in_wt = true;
                        wt_buf.clear();
                        has_preserve = check_spacing
                            && e.attributes().flatten().any(|a| {
                                a.key.as_ref() == "xml:space" && a.value.as_ref() == "preserve"
                            });
                    }
                    "w:delText" if is_doc && !run_stack.is_empty() => {
                        in_del_text = true;
                        del_text_buf.clear();
                    }
                    "w:sym"
                    | "w:noBreakHyphen"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:pgNum"
                    | "w:ruby"
                        if is_doc =>
                    {
                        if let Some(cur_run) =
                            active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth)
                        {
                            cur_run.has_visible_content = true;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                if is_doc && qn.as_ref() == "w:p" {
                    next_para_idx += 1;
                } else if qn.as_ref() == "w:docGrid" && sect_pr_change_depth == 0 {
                    if let Some(st) = cjk.as_deref_mut() {
                        st.has_doc_grid = true;
                    }
                } else if qn.as_ref() == "w:rFonts" && pr_change_depth == 0 {
                    handle_rfonts_event(
                        e,
                        is_doc,
                        ppr_depth == 0 && math_depth == 0,
                        &p_stack,
                        &mut run_stack,
                        acc,
                    );
                } else if is_doc
                    && matches!(
                        qn.as_ref(),
                        "w:sym"
                            | "w:noBreakHyphen"
                            | "w:footnoteReference"
                            | "w:endnoteReference"
                            | "w:pgNum"
                    )
                {
                    if let Some(cur_run) =
                        active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth)
                    {
                        cur_run.has_visible_content = true;
                    }
                }
            }
            Ok(Event::Text(ref e)) if fallback_depth == 0 => {
                if in_wt {
                    wt_buf.push_str(&e.xml10_content());
                } else if in_del_text {
                    del_text_buf.push_str(&e.xml10_content());
                }
            }
            Ok(Event::GeneralRef(ref e)) if fallback_depth == 0 => {
                if in_wt {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        wt_buf.push_str(&t);
                    }
                } else if in_del_text {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        del_text_buf.push_str(&t);
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 {
                    match qn.as_ref() {
                        "w:t" if check_spacing || is_doc => {
                            if in_wt && !wt_buf.is_empty() {
                                if is_doc && !wt_buf.trim().is_empty() {
                                    if let Some(cur_run) = active_run_mut(
                                        &mut run_stack,
                                        &p_stack,
                                        ppr_depth,
                                        math_depth,
                                    ) {
                                        cur_run.has_visible_content = true;
                                    }
                                }
                                if check_spacing || (is_doc && cjk.is_some()) {
                                    let active = active_run_mut(
                                        &mut run_stack,
                                        &p_stack,
                                        ppr_depth,
                                        math_depth,
                                    );
                                    let in_active_run = active.is_some() && del_depth == 0;
                                    let run_has_east_asia = active.is_some_and(|r| r.has_east_asia);
                                    handle_wt_text(
                                        &wt_buf,
                                        check_spacing,
                                        has_preserve,
                                        is_doc,
                                        ppr_depth,
                                        math_depth,
                                        del_depth,
                                        in_active_run,
                                        run_has_east_asia,
                                        &p_stack,
                                        issues,
                                        cjk.as_deref_mut(),
                                    );
                                }
                            }
                            in_wt = false;
                            wt_buf.clear();
                            has_preserve = false;
                        }
                        "w:delText" if is_doc => {
                            if in_del_text && !del_text_buf.trim().is_empty() {
                                if let Some(cur_run) =
                                    active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth)
                                {
                                    cur_run.has_visible_content = true;
                                }
                            }
                            in_del_text = false;
                            del_text_buf.clear();
                        }
                        "w:r" if is_doc && ppr_depth == 0 && math_depth == 0 => {
                            if let Some(finished) = run_stack.pop() {
                                if finished.has_visible_content {
                                    for slots in finished.rfonts_entries {
                                        commit_rfonts_slots(slots, finished.para_idx, acc);
                                    }
                                }
                            }
                        }
                        "w:pPrChange" | "w:rPrChange" => {
                            pr_change_depth = pr_change_depth.saturating_sub(1);
                        }
                        "w:sectPrChange" => {
                            sect_pr_change_depth = sect_pr_change_depth.saturating_sub(1);
                        }
                        "w:pPr" if !p_stack.is_empty() && pr_change_depth == 0 => {
                            ppr_depth = ppr_depth.saturating_sub(1);
                        }
                        "m:oMath" | "m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                        "w:del" | "w:moveFrom" if ppr_depth == 0 => {
                            del_depth = del_depth.saturating_sub(1);
                        }
                        "w:p" if is_doc => {
                            p_stack.pop();
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn active_run_mut<'a>(
    run_stack: &'a mut [PendingRunScan],
    p_stack: &[usize],
    ppr_depth: usize,
    math_depth: usize,
) -> Option<&'a mut PendingRunScan> {
    if ppr_depth != 0 || math_depth != 0 {
        return None;
    }
    let cur_para = p_stack.last().copied();
    run_stack.last_mut().filter(|r| r.para_idx == cur_para)
}

fn extract_rfonts_slots(e: &quick_xml::events::BytesStart<'_>) -> Vec<(&'static str, String)> {
    let mut slot_values: Vec<(&'static str, String)> = Vec::new();
    for attr in e.attributes().flatten() {
        let slot = match attr.key.as_ref() {
            "w:ascii" => Some("ascii"),
            "w:hAnsi" => Some("hAnsi"),
            "w:eastAsia" => Some("eastAsia"),
            "w:cs" => Some("cs"),
            _ => None,
        };
        if let Some(slot_name) = slot {
            let decoded = wordx_span::decode_attr_value(&attr)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            let val = decoded.trim().to_string();
            if !val.is_empty() {
                slot_values.push((slot_name, val));
            }
        }
    }
    slot_values
}

fn handle_rfonts_event(
    e: &quick_xml::events::BytesStart<'_>,
    is_doc: bool,
    in_body_run_scope: bool,
    p_stack: &[usize],
    run_stack: &mut [PendingRunScan],
    acc: &mut BTreeMap<String, FontAccum>,
) {
    let slots = extract_rfonts_slots(e);
    if slots.is_empty() {
        return;
    }
    if is_doc && in_body_run_scope {
        let cur_para = p_stack.last().copied();
        if let Some(cur_run) = run_stack.last_mut().filter(|r| r.para_idx == cur_para) {
            if slots.iter().any(|(slot, _)| *slot == "eastAsia") {
                cur_run.has_east_asia = true;
            }
            cur_run.rfonts_entries.push(slots);
            return;
        }
    }
    commit_rfonts_slots(
        slots,
        if is_doc {
            p_stack.last().copied()
        } else {
            None
        },
        acc,
    );
}

fn commit_rfonts_slots(
    slot_values: Vec<(&'static str, String)>,
    para_idx: Option<usize>,
    acc: &mut BTreeMap<String, FontAccum>,
) {
    // If a portable Latin font (Times New Roman / Arial / DejaVu / Liberation / Noto) is paired
    // in the same w:rFonts element for Latin slots, do not flag a secondary slot unless that slot
    // itself carries an OS-specific font.
    let latin_has_portable = slot_values
        .iter()
        .any(|(slot, val)| matches!(*slot, "ascii" | "hAnsi") && is_portable_latin_font(val));

    for (slot_name, font_name) in slot_values {
        if latin_has_portable
            && matches!(slot_name, "ascii" | "hAnsi")
            && !is_portable_latin_font(&font_name)
        {
            continue;
        }
        let entry = acc.entry(font_name.clone()).or_default();
        entry.slots.insert(slot_name.to_string());
        entry.occurrences += 1;
        if entry.first_snippet.is_empty() {
            entry.first_para_idx = para_idx;
            entry.first_snippet = format!(r#"w:{slot_name}="{font_name}""#);
        }
    }
}

fn finalize_font_audit(acc: BTreeMap<String, FontAccum>) -> FontAuditReport {
    let has_portable_latin = acc.keys().any(|name| is_portable_latin_font(name));

    let mut fonts = Vec::with_capacity(acc.len());
    let mut drift_warnings = Vec::new();

    for (name, data) in acc {
        let reason = classify_os_specific_font(&name);
        let os_specific = reason.is_some();
        if let Some(msg) = reason {
            let pairing_note = if !has_portable_latin {
                " (no portable Times New Roman/Arial/DejaVu/Liberation/Noto fallback declared)"
            } else {
                ""
            };
            drift_warnings.push(LintIssue {
                code: "FONT_PLATFORM_DRIFT".to_string(),
                severity: LintSeverity::Warning,
                para_idx: data.first_para_idx,
                message: format!(
                    "non-portable font '{name}' ({}): {msg}{pairing_note}",
                    data.slots.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
                snippet: data.first_snippet,
            });
        }
        fonts.push(FontUsage {
            name,
            slots: data.slots.into_iter().collect(),
            occurrences: data.occurrences,
            os_specific,
            reason: reason.map(str::to_string),
        });
    }

    let portable_only = drift_warnings.is_empty();
    FontAuditReport {
        fonts,
        drift_warnings,
        portable_only,
    }
}

/// Audits `w:ascii`, `w:hAnsi`, `w:eastAsia`, and `w:cs` font declarations across
/// `word/document.xml` and optional `word/styles.xml`, flagging OS-specific fonts with
/// `FONT_PLATFORM_DRIFT` warnings when portable cross-platform fonts are absent.
pub fn audit_document_fonts(doc_xml: &str, styles_xml: Option<&str>) -> FontAuditReport {
    let mut acc: BTreeMap<String, FontAccum> = BTreeMap::new();
    scan_rfonts(doc_xml, true, &mut acc);
    if let Some(sxml) = styles_xml {
        scan_rfonts(sxml, false, &mut acc);
    }
    finalize_font_audit(acc)
}

/// Runs deterministic structural, citation, math, spacing, and academic
/// typography checks across `word/document.xml` in a single XML pass.
pub fn lint_document(xml: &str, index: &DocumentIndex, profile: LintProfile) -> Vec<LintIssue> {
    lint_document_with_styles(xml, None, index, profile)
}

fn year_hyphen_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(1\d{3}|20\d{2})-(1\d{3}|20\d{2})\b").ok())
        .as_ref()
}

fn is_horizontal_ws(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\n' | '\r')
}

fn ends_with_word_ci(s: &str, word: &str) -> bool {
    if s.len() < word.len() {
        return false;
    }
    let split = s.len() - word.len();
    if !s.is_char_boundary(split) {
        return false;
    }
    let (before, tail) = s.split_at(split);
    if !tail.eq_ignore_ascii_case(word) {
        return false;
    }
    before
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
}

fn is_preceded_by_page_range_marker(prefix: &str) -> bool {
    let trimmed = prefix.trim_end_matches(is_horizontal_ws);
    if trimmed.ends_with(':') || trimmed.ends_with('：') {
        return true;
    }
    if ends_with_word_ci(trimmed, "pp.") || ends_with_word_ci(trimmed, "p.") {
        return true;
    }
    let had_ws = trimmed.len() < prefix.len();
    had_ws && (ends_with_word_ci(trimmed, "pages") || ends_with_word_ci(trimmed, "page"))
}

fn ascii_neg_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|[^A-Za-z0-9_−–-])(-\d+(?:\.\d+)?)").ok())
        .as_ref()
}

fn upper_p_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bP\s*[<=]\s*0\.\d+").ok())
        .as_ref()
}

fn paren_acronym_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(([A-Z][A-Z0-9-]{1,10})s?\)").ok())
        .as_ref()
}

fn bureaucratic_plural_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b([A-Za-z]{3,})\((?:e?s)\)").ok())
        .as_ref()
}

fn paren_symbol_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(([^()\r\n]{1,24})\)").ok())
        .as_ref()
}

fn caption_prefix_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?:extended\s+data|supplementary)\s+)?(?:fig(?:ure)?\.?|table)\s*(?:[Ss]\d+|\d+(?:[.\-–]\d+)?)|^(?:附?[图表])\s*(?:[Ss]\d+|\d+(?:[.\-–]\d+)?)",
        )
        .ok()
    })
    .as_ref()
}

fn section_num_prefix_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:\d+(?:\.\d+)*\.?|[IVX]+\.)\s+\S+").ok())
        .as_ref()
}

fn leading_section_number_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:\d+(?:\.\d+)*\.?|[IVX]+\.|[A-Z]\.|第[一二三四五六七八九十\d]+[章节部分])\s+",
        )
        .ok()
    })
    .as_ref()
}

fn appendix_or_supp_section_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:appendix|appendices|supplementary\s+(?:note|section|method|discussion|text|information|material)s?|supporting\s+information|extended\s+data)\b(?:\s+[a-z0-9]+)?(?:\s*[:.–—-].*)?$|^附录\s*[a-z0-9一二三四五六七八九十]+(?:\s*[:：.–—-].*)?$",
        )
        .ok()
    })
    .as_ref()
}

fn bracketed_ref_prefix_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\[\d{1,4}\]\s*").ok())
        .as_ref()
}

fn numbered_ref_prefix_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{1,4}[.)]\s+").ok())
        .as_ref()
}

fn comma_initial_author_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:(?i:van|von|de|del|della|da|di|le|la|du|den|der|ter|ten|st\.?)\s+)*\p{Lu}[\p{L}'’–-]{1,30},\s+(?:\p{Lu}\.|\p{Lu}{1,3}[,;:]|\p{Lu}\s+\p{Lu}\b|\p{Lu}[-–]\p{Lu}\b)",
        )
        .ok()
    })
    .as_ref()
}

fn any_comma_initial_author_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\p{Lu}[\p{L}'’–-]{1,30},\s+\p{Lu}\.").ok())
        .as_ref()
}

fn ref_amp_author_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:,\s*(?:&|and)\s+|\s+&\s+)\p{Lu}[\p{L}'’–-]{1,30}").ok())
        .as_ref()
}

fn vancouver_author_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:(?i:van|von|de|del|della|da|di|le|la|du|den|der|ter|ten)\s+)*\p{Lu}[\p{L}'’–-]{1,30}\s+\p{Lu}{1,3},",
        )
        .ok()
    })
    .as_ref()
}

fn ref_pub_year_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\((?:18|19|20)\d{2}[a-z]?\)|(?:[.,;]\s*(?:18|19|20)\d{2}[a-z]?(?:[.,;:]|\s|$))",
        )
        .ok()
    })
    .as_ref()
}

fn ref_strong_bib_marker_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\bdoi\s*:|https?://(?:dx\.)?doi\.org/|\b10\.\d{4,9}/\S+|\barxiv:\s*\d{4}\.\d+)|\[(?:J|M|C|D|R|S|P|N|EB/OL|J/OL|M/OL|DB/OL)\]|\b(?:18|19|20)\d{2}[a-z]?;\s*\d+|\b\d{1,4}\s*(?:\(\d{1,4}\))?\s*[,:]\s*(?:pp?\.\s*)?\d{1,6}\s*[–-]\s*\d{1,6}\b|\bpp\.\s*\d{1,6}\s*[–-]\s*\d{1,6}\b",
        )
        .ok()
    })
    .as_ref()
}

fn ref_et_al_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bet\s+al\.").ok()).as_ref()
}

/// Runs deterministic structural, citation, math, spacing, cross-platform font drift
/// (including optional `word/styles.xml`), and academic typography checks across
/// `word/document.xml` without re-scanning `xml`.
pub fn lint_document_with_styles(
    xml: &str,
    styles_xml: Option<&str>,
    index: &DocumentIndex,
    profile: LintProfile,
) -> Vec<LintIssue> {
    lint_document_with_numbering(xml, styles_xml, None, index, profile)
}

/// Runs all lint checks including numbering font sync (`NUM_FONT_DESYNC`) and
/// duplicate/reset heading numbering (`NUM_DUPLICATE_HEADING`) when `word/numbering.xml`
/// is supplied.
pub fn lint_document_with_numbering(
    xml: &str,
    styles_xml: Option<&str>,
    numbering_xml: Option<&str>,
    index: &DocumentIndex,
    profile: LintProfile,
) -> Vec<LintIssue> {
    lint_document_with_settings(xml, styles_xml, numbering_xml, None, index, profile)
}

/// Checks `word/settings.xml` for truthy `<w:updateFields>` (`FIELD_UPDATE_ON_OPEN`)
/// under `Academic`, `Nature`, and `Submission` profiles.
pub fn lint_settings_update_fields(settings_xml: &str, profile: LintProfile) -> Vec<LintIssue> {
    let mut issues = Vec::new();
    if !matches!(
        profile,
        LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
    ) || !settings_xml.contains("updateFields")
    {
        return issues;
    }

    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth == 0
                    && e.name().as_ref() == "w:updateFields"
                    && is_update_fields_truthy(e)
                {
                    issues.push(LintIssue {
                        code: "FIELD_UPDATE_ON_OPEN".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: None,
                        message: "word/settings.xml enables <w:updateFields>, causing Word to prompt or recalculate fields on open; run `wordx sanitize --clear-update-fields`".to_string(),
                        snippet: settings_xml[ev_start..ev_end].chars().take(120).collect(),
                    });
                    break;
                }
            }
            Event::Empty(ref e)
                if fallback_depth == 0
                    && e.name().as_ref() == "w:updateFields"
                    && is_update_fields_truthy(e) =>
            {
                issues.push(LintIssue {
                    code: "FIELD_UPDATE_ON_OPEN".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: None,
                    message: "word/settings.xml enables <w:updateFields>, causing Word to prompt or recalculate fields on open; run `wordx sanitize --clear-update-fields`".to_string(),
                    snippet: settings_xml[ev_start..ev_end].chars().take(120).collect(),
                });
                break;
            }
            Event::End(ref e) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth = fallback_depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    issues
}

fn is_update_fields_truthy(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == "w:val" {
            let v = a.value.trim().to_ascii_lowercase();
            return matches!(v.as_str(), "true" | "1" | "on");
        }
    }
    true
}

#[cfg(test)]
fn check_dirty_fields_on_open(xml: &str, issues: &mut Vec<LintIssue>) {
    if !xml.contains("w:dirty") {
        return;
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut dirty_count = 0usize;
    let mut first_para: Option<usize> = None;
    let mut first_snippet = String::new();

    let has_truthy_dirty = |e: &quick_xml::events::BytesStart<'_>| -> bool {
        e.attributes().flatten().any(|a| {
            a.key.as_ref() == "w:dirty" && {
                let v = a.value.trim();
                v.eq_ignore_ascii_case("true") || v == "1"
            }
        })
    };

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
                match qn.as_ref() {
                    "w:p" => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    "w:fldChar" | "w:fldSimple" if has_truthy_dirty(e) => {
                        if dirty_count == 0 {
                            first_para = p_stack.last().copied();
                            first_snippet = xml[ev_start..ev_end].chars().take(120).collect();
                        }
                        dirty_count += 1;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) if fallback_depth == 0 => match e.name().as_ref() {
                "w:p" => next_para_idx += 1,
                "w:fldChar" | "w:fldSimple" if has_truthy_dirty(e) => {
                    if dirty_count == 0 {
                        first_para = p_stack.last().copied();
                        first_snippet = xml[ev_start..ev_end].chars().take(120).collect();
                    }
                    dirty_count += 1;
                }
                _ => {}
            },
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 && qn.as_ref() == "w:p" {
                    p_stack.pop();
                }
            }
            _ => {}
        }
    }

    emit_dirty_fields_on_open(dirty_count, first_para, &first_snippet, issues);
}

fn emit_dirty_fields_on_open(
    dirty_count: usize,
    first_para: Option<usize>,
    first_snippet: &str,
    issues: &mut Vec<LintIssue>,
) {
    if dirty_count > 0 {
        issues.push(LintIssue {
            code: "FIELD_UPDATE_ON_OPEN".to_string(),
            severity: LintSeverity::Warning,
            para_idx: first_para,
            message: format!(
                "word/document.xml has {dirty_count} field(s) with w:dirty=\"true\"/\"1\", causing Word to prompt or recalculate fields on open; run `wordx sanitize --clear-update-fields`"
            ),
            snippet: first_snippet.to_string(),
        });
    }
}

fn has_truthy_dirty_attr(e: &quick_xml::events::BytesStart<'_>) -> bool {
    e.attributes().flatten().any(|a| {
        a.key.as_ref() == "w:dirty" && {
            let v = a.value.trim();
            v.eq_ignore_ascii_case("true") || v == "1"
        }
    })
}

fn merge_font_acc(
    doc_acc: &BTreeMap<String, FontAccum>,
    styles_acc: &BTreeMap<String, FontAccum>,
) -> BTreeMap<String, FontAccum> {
    let mut merged = doc_acc.clone();
    for (name, sdata) in styles_acc {
        let entry = merged.entry(name.clone()).or_default();
        entry.slots.extend(sdata.slots.iter().cloned());
        entry.occurrences += sdata.occurrences;
        if entry.first_snippet.is_empty() {
            entry.first_para_idx = sdata.first_para_idx;
            entry.first_snippet = sdata.first_snippet.clone();
        }
    }
    merged
}

/// Single-pass parsed cache of `word/styles.xml` shared across all lint rules
/// (`FONT_PLATFORM_DRIFT`, `FONT_MOJIBAKE`, `FONT001`/`FONT002`, `W005`, `ACR001`/`ACR002`,
/// `PAG001`/`PAG002`, format/numbering/layout rules, and `TOC_STYLE_DRIFT`).
#[derive(Default)]
pub struct StylesLintCache {
    font_acc: BTreeMap<String, FontAccum>,
    used_rfonts: BTreeSet<String>,
    mojibake: BTreeMap<String, MojibakeAccum>,
    pagination: StylesPaginationInfo,
    runtime_catalog: Option<crate::styles::StylesRuntimeCatalog>,
    bordered_table_styles: BTreeSet<String>,
    toc_catalog: TocStylesCatalog,
    has_styles_xml: bool,
}

impl StylesLintCache {
    /// Parses optional `word/styles.xml` in a single `quick_xml::Reader` pass.
    pub fn parse(styles_xml: Option<&str>) -> Self {
        let Some(sxml) = styles_xml else {
            return Self::default();
        };
        record_styles_xml_scan();

        let mut cache = Self {
            has_styles_xml: true,
            ..Self::default()
        };
        let mut rt_cat = crate::styles::StylesRuntimeCatalog::default();
        let mut rt_xml_ok = true;

        let mut reader = Reader::from_str(sxml);
        reader.config_mut().trim_text(false);

        let mut fallback_depth = 0usize;
        let mut ppr_change_depth = 0usize;
        let mut rpr_change_depth = 0usize;

        let mut in_doc_defaults = false;
        let mut in_ppr_default = false;
        let mut in_rpr_default = false;
        let mut default_ppr = false;
        let mut default_rpr = false;

        let mut in_style = false;
        let mut style_depth = 0usize;

        // StylesRuntimeCatalog per-style state
        let mut cur_rt_style = crate::styles::StyleRuntimeInfo::default();
        let mut in_rt_ppr = false;
        let mut in_rt_numpr = false;
        let mut in_rt_rpr = false;

        // StylesPaginationInfo per-style state
        let mut cur_pag_id: Option<String> = None;
        let mut cur_pag_node = StylePaginationNode::default();
        let mut in_pag_ppr = false;

        // Bordered table style state
        let mut cur_tbl_id: Option<String> = None;
        let mut in_tbl_borders = false;
        let mut tbl_has_real_border = false;

        // TocStylesCatalog per-style state
        let mut cur_toc_id = String::new();
        let mut cur_toc_is_para = true;
        let mut cur_toc_node = TocStyleNode::default();
        let mut in_toc_ppr = false;
        let mut in_toc_tabs = false;
        let mut in_toc_rpr = false;

        let record_rfonts_all =
            |e: &quick_xml::events::BytesStart<'_>,
             is_w_rfonts: bool,
             font_acc: &mut BTreeMap<String, FontAccum>,
             used_rfonts: &mut BTreeSet<String>,
             mojibake: &mut BTreeMap<String, MojibakeAccum>| {
                let slots = extract_rfonts_slots(e);
                if slots.is_empty() {
                    return;
                }
                for (slot_name, val) in &slots {
                    used_rfonts.insert(val.clone());
                    if is_w_rfonts && let Some(suggested) = detect_mojibake_font(val) {
                        let entry = mojibake
                            .entry(val.clone())
                            .or_insert_with(|| MojibakeAccum {
                                suggested,
                                occurrences: 0,
                                first_para_idx: None,
                                first_snippet: format!(r#"w:{slot_name}="{val}""#),
                            });
                        entry.occurrences += 1;
                    }
                }
                if is_w_rfonts {
                    commit_rfonts_slots(slots, None, font_acc);
                }
            };

        let record_rt_rpr_elem =
            |name: &str,
             e: &quick_xml::events::BytesStart<'_>,
             target: &mut crate::styles::StyleRuntimeInfo| match name {
                "w:rFonts" => {
                    if let Some(f) =
                        read_xml_attr(e, "w:ascii").or_else(|| read_xml_attr(e, "w:hAnsi"))
                    {
                        let t = f.trim();
                        if !t.is_empty() {
                            target.font_ascii = Some(t.to_string());
                        }
                    }
                    if let Some(ea) = read_xml_attr(e, "w:eastAsia") {
                        let t = ea.trim();
                        if !t.is_empty() {
                            target.font_east_asia = Some(t.to_string());
                        }
                    }
                }
                "w:sz" => {
                    if let Some(hp) =
                        read_xml_attr(e, "w:val").and_then(|v| v.trim().parse::<u32>().ok())
                    {
                        target.size_half_pt = Some(hp);
                    }
                }
                "w:color" => {
                    if let Some(c) = read_xml_attr(e, "w:val") {
                        let t = c.trim();
                        if !t.is_empty() && !t.eq_ignore_ascii_case("auto") {
                            target.color = Some(t.trim_start_matches('#').to_ascii_uppercase());
                        }
                    }
                }
                "w:b" => target.bold = Some(parse_w_on_off(e)),
                "w:i" => target.italic = Some(parse_w_on_off(e)),
                "w:caps" => target.caps = Some(parse_w_on_off(e)),
                _ => {}
            };

        let record_rt_ppr_elem =
            |name: &str,
             e: &quick_xml::events::BytesStart<'_>,
             in_numpr: bool,
             target: &mut crate::styles::StyleRuntimeInfo| {
                match name {
                    "w:outlineLvl" => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            target.outline_lvl = Some(v);
                        }
                    }
                    "w:snapToGrid" => target.snap_to_grid = Some(parse_w_on_off(e)),
                    "w:numId" if in_numpr => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u64>().ok())
                        {
                            target.num_id = Some(v);
                        }
                    }
                    "w:ilvl" if in_numpr => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            target.ilvl = Some(v);
                        }
                    }
                    _ => {}
                }
            };

        let record_toc_rfonts = |e: &quick_xml::events::BytesStart<'_>,
                                 ascii: &mut Option<String>,
                                 hansi: &mut Option<String>,
                                 east_asia: &mut Option<String>,
                                 cs: &mut Option<String>| {
            if let Some(v) = read_xml_attr(e, "w:ascii") {
                let t = v.trim();
                if !t.is_empty() && ascii.is_none() {
                    *ascii = Some(t.to_string());
                }
            }
            if let Some(v) = read_xml_attr(e, "w:hAnsi") {
                let t = v.trim();
                if !t.is_empty() && hansi.is_none() {
                    *hansi = Some(t.to_string());
                }
            }
            if let Some(v) = read_xml_attr(e, "w:eastAsia") {
                let t = v.trim();
                if !t.is_empty() && east_asia.is_none() {
                    *east_asia = Some(t.to_string());
                }
            }
            if let Some(v) = read_xml_attr(e, "w:cs") {
                let t = v.trim();
                if !t.is_empty() && cs.is_none() {
                    *cs = Some(t.to_string());
                }
            }
        };

        let record_toc_tab = |e: &quick_xml::events::BytesStart<'_>, node: &mut TocStyleNode| {
            let val = read_xml_attr(e, "w:val")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if val == "clear" {
                node.clears_tabs = true;
                return;
            }
            let leader = read_xml_attr(e, "w:leader")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let pos_ok = read_xml_attr(e, "w:pos")
                .and_then(|v| v.trim().parse::<i64>().ok())
                .is_some_and(|p| p > 0);
            if val == "right" && leader == "dot" && pos_ok {
                node.has_right_dot_leader_tab = true;
            }
        };

        let check_real_border = |e: &quick_xml::events::BytesStart<'_>| -> bool {
            read_xml_attr(e, "w:val").is_some_and(|v| {
                let low = v.trim().to_ascii_lowercase();
                !low.is_empty() && low != "none" && low != "nil"
            })
        };

        loop {
            match reader.read_event() {
                Ok(Event::Eof) => break,
                Err(_) => {
                    rt_xml_ok = false;
                    break;
                }
                Ok(Event::Start(ref e)) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == "mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }
                    let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                    if ln == "pPrChange" {
                        ppr_change_depth += 1;
                        if in_style {
                            style_depth += 1;
                        }
                        continue;
                    }
                    if ln == "rPrChange" {
                        rpr_change_depth += 1;
                        if in_style {
                            style_depth += 1;
                        }
                        continue;
                    }
                    let pr_change = ppr_change_depth > 0 || rpr_change_depth > 0;
                    if pr_change {
                        if in_style {
                            style_depth += 1;
                        }
                        // Bordered table styles did not skip rPrChange, only relevant inside w:tblBorders
                        if in_tbl_borders
                            && matches!(
                                qname,
                                "w:top"
                                    | "w:left"
                                    | "w:bottom"
                                    | "w:right"
                                    | "w:insideH"
                                    | "w:insideV"
                            )
                            && check_real_border(e)
                        {
                            tbl_has_real_border = true;
                        }
                        continue;
                    }

                    if ln == "rFonts" {
                        record_rfonts_all(
                            e,
                            qname == "w:rFonts",
                            &mut cache.font_acc,
                            &mut cache.used_rfonts,
                            &mut cache.mojibake,
                        );
                    }

                    if qname == "w:docDefaults" {
                        in_doc_defaults = true;
                    } else if in_doc_defaults {
                        match qname {
                            "w:pPrDefault" => in_ppr_default = true,
                            "w:rPrDefault" => in_rpr_default = true,
                            "w:pPr" if in_ppr_default => default_ppr = true,
                            "w:rPr" if in_rpr_default => default_rpr = true,
                            _ => {
                                if default_rpr {
                                    record_rt_rpr_elem(qname, e, &mut rt_cat.defaults);
                                    if qname == "w:rFonts" {
                                        record_toc_rfonts(
                                            e,
                                            &mut cache.toc_catalog.default_ascii,
                                            &mut cache.toc_catalog.default_hansi,
                                            &mut cache.toc_catalog.default_east_asia,
                                            &mut cache.toc_catalog.default_cs,
                                        );
                                    }
                                } else if default_ppr {
                                    record_rt_ppr_elem(qname, e, false, &mut rt_cat.defaults);
                                    match qname {
                                        "w:keepNext" => {
                                            cache.pagination.default_keep_next =
                                                Some(parse_w_on_off(e));
                                        }
                                        "w:widowControl" => {
                                            cache.pagination.default_widow_control =
                                                Some(parse_w_on_off(e));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    } else if qname == "w:style" && !in_style {
                        in_style = true;
                        style_depth = 1;
                        let style_id = read_xml_attr(e, "w:styleId");
                        let style_type = read_xml_attr(e, "w:type");
                        let is_default = read_xml_attr(e, "w:default")
                            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on"));

                        // Runtime catalog
                        cur_rt_style = crate::styles::StyleRuntimeInfo {
                            style_id: style_id.clone().unwrap_or_default(),
                            style_type: style_type.clone().unwrap_or_default(),
                            is_default,
                            ..Default::default()
                        };
                        in_rt_ppr = false;
                        in_rt_numpr = false;
                        in_rt_rpr = false;

                        // Pagination info
                        let is_pag_para = style_type
                            .as_deref()
                            .is_none_or(|t| t.trim() == "paragraph");
                        cur_pag_id = if is_pag_para { style_id.clone() } else { None };
                        cur_pag_node = StylePaginationNode::default();
                        in_pag_ppr = false;

                        // Bordered table styles
                        let is_tbl = style_type.as_deref() == Some("table");
                        cur_tbl_id = if is_tbl { style_id.clone() } else { None };
                        in_tbl_borders = false;
                        tbl_has_real_border = false;

                        // TOC styles catalog
                        cur_toc_id = style_id.unwrap_or_default();
                        cur_toc_is_para = style_type
                            .as_deref()
                            .is_none_or(|t| t.trim().eq_ignore_ascii_case("paragraph"));
                        cur_toc_node = TocStyleNode::default();
                        in_toc_ppr = false;
                        in_toc_tabs = false;
                        in_toc_rpr = false;
                    } else if in_style {
                        style_depth += 1;

                        // Bordered table styles
                        if qname == "w:tblBorders" && cur_tbl_id.is_some() {
                            in_tbl_borders = true;
                        } else if in_tbl_borders
                            && matches!(
                                qname,
                                "w:top"
                                    | "w:left"
                                    | "w:bottom"
                                    | "w:right"
                                    | "w:insideH"
                                    | "w:insideV"
                            )
                            && check_real_border(e)
                        {
                            tbl_has_real_border = true;
                        }

                        // Pagination info
                        match qname {
                            "w:name" if cur_pag_id.is_some() && !in_pag_ppr => {
                                if let Some(v) = read_xml_attr(e, "w:val") {
                                    cur_pag_node.name = Some(v);
                                }
                            }
                            "w:basedOn" if cur_pag_id.is_some() && !in_pag_ppr => {
                                if let Some(v) = read_xml_attr(e, "w:val") {
                                    cur_pag_node.based_on = Some(v);
                                }
                            }
                            "w:pPr" if cur_pag_id.is_some() => in_pag_ppr = true,
                            "w:outlineLvl" if in_pag_ppr => {
                                if let Some(v) = read_xml_attr(e, "w:val")
                                    .and_then(|s| s.trim().parse::<u8>().ok())
                                {
                                    cur_pag_node.outline_lvl = Some(v);
                                }
                            }
                            "w:keepNext" if in_pag_ppr => {
                                cur_pag_node.keep_next = Some(parse_w_on_off(e));
                            }
                            "w:widowControl" if in_pag_ppr => {
                                cur_pag_node.widow_control = Some(parse_w_on_off(e));
                            }
                            _ => {}
                        }

                        // Runtime catalog & TOC catalog
                        if style_depth == 2 {
                            match qname {
                                "w:name" => {
                                    let v = read_xml_attr(e, "w:val");
                                    cur_rt_style.name = v.clone();
                                    cur_toc_node.name = v;
                                }
                                "w:basedOn" => {
                                    let v = read_xml_attr(e, "w:val");
                                    cur_rt_style.based_on = v.clone();
                                    cur_toc_node.based_on = v;
                                }
                                "w:pPr" => {
                                    in_rt_ppr = true;
                                    in_toc_ppr = true;
                                }
                                "w:rPr" => {
                                    in_rt_rpr = true;
                                    in_toc_rpr = true;
                                }
                                _ => {}
                            }
                        } else {
                            if in_rt_ppr {
                                if style_depth == 3 && qname == "w:numPr" {
                                    in_rt_numpr = true;
                                } else if style_depth == 3 || in_rt_numpr {
                                    record_rt_ppr_elem(qname, e, in_rt_numpr, &mut cur_rt_style);
                                }
                            } else if in_rt_rpr && style_depth == 3 {
                                record_rt_rpr_elem(qname, e, &mut cur_rt_style);
                            }

                            if in_toc_ppr && style_depth == 3 && qname == "w:tabs" {
                                in_toc_tabs = true;
                            } else if in_toc_tabs && style_depth == 4 && qname == "w:tab" {
                                record_toc_tab(e, &mut cur_toc_node);
                            } else if in_toc_rpr && style_depth == 3 && qname == "w:rFonts" {
                                record_toc_rfonts(
                                    e,
                                    &mut cur_toc_node.font_ascii,
                                    &mut cur_toc_node.font_hansi,
                                    &mut cur_toc_node.font_east_asia,
                                    &mut cur_toc_node.font_cs,
                                );
                            }
                        }
                    }
                }
                Ok(Event::Empty(ref e)) => {
                    if fallback_depth > 0 {
                        continue;
                    }
                    let qn = e.name();
                    let qname = qn.as_ref();
                    let pr_change = ppr_change_depth > 0 || rpr_change_depth > 0;
                    if in_tbl_borders
                        && matches!(
                            qname,
                            "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH" | "w:insideV"
                        )
                        && check_real_border(e)
                    {
                        tbl_has_real_border = true;
                    }
                    if pr_change {
                        continue;
                    }
                    let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                    if ln == "rFonts" {
                        record_rfonts_all(
                            e,
                            qname == "w:rFonts",
                            &mut cache.font_acc,
                            &mut cache.used_rfonts,
                            &mut cache.mojibake,
                        );
                    }

                    if in_doc_defaults {
                        if default_rpr {
                            record_rt_rpr_elem(qname, e, &mut rt_cat.defaults);
                            if qname == "w:rFonts" {
                                record_toc_rfonts(
                                    e,
                                    &mut cache.toc_catalog.default_ascii,
                                    &mut cache.toc_catalog.default_hansi,
                                    &mut cache.toc_catalog.default_east_asia,
                                    &mut cache.toc_catalog.default_cs,
                                );
                            }
                        } else if default_ppr {
                            record_rt_ppr_elem(qname, e, false, &mut rt_cat.defaults);
                            match qname {
                                "w:keepNext" => {
                                    cache.pagination.default_keep_next = Some(parse_w_on_off(e));
                                }
                                "w:widowControl" => {
                                    cache.pagination.default_widow_control =
                                        Some(parse_w_on_off(e));
                                }
                                _ => {}
                            }
                        }
                    } else if qname == "w:style" && !in_style {
                        let style_id = read_xml_attr(e, "w:styleId");
                        let style_type = read_xml_attr(e, "w:type");
                        let info = crate::styles::StyleRuntimeInfo {
                            style_id: style_id.clone().unwrap_or_default(),
                            style_type: style_type.clone().unwrap_or_default(),
                            is_default: read_xml_attr(e, "w:default")
                                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
                            ..Default::default()
                        };
                        if !info.style_id.is_empty() {
                            if info.is_default
                                && info.style_type == "paragraph"
                                && rt_cat.default_paragraph_style_id.is_none()
                            {
                                rt_cat.default_paragraph_style_id = Some(info.style_id.clone());
                            }
                            rt_cat.styles.insert(info.style_id.clone(), info);
                        }
                        let is_pag_para = style_type
                            .as_deref()
                            .is_none_or(|t| t.trim() == "paragraph");
                        if is_pag_para && let Some(id) = style_id {
                            cache
                                .pagination
                                .styles
                                .insert(id, StylePaginationNode::default());
                        }
                    } else if in_style {
                        // Pagination info
                        match qname {
                            "w:name" if cur_pag_id.is_some() && !in_pag_ppr => {
                                if let Some(v) = read_xml_attr(e, "w:val") {
                                    cur_pag_node.name = Some(v);
                                }
                            }
                            "w:basedOn" if cur_pag_id.is_some() && !in_pag_ppr => {
                                if let Some(v) = read_xml_attr(e, "w:val") {
                                    cur_pag_node.based_on = Some(v);
                                }
                            }
                            "w:outlineLvl" if in_pag_ppr => {
                                if let Some(v) = read_xml_attr(e, "w:val")
                                    .and_then(|s| s.trim().parse::<u8>().ok())
                                {
                                    cur_pag_node.outline_lvl = Some(v);
                                }
                            }
                            "w:keepNext" if in_pag_ppr => {
                                cur_pag_node.keep_next = Some(parse_w_on_off(e));
                            }
                            "w:widowControl" if in_pag_ppr => {
                                cur_pag_node.widow_control = Some(parse_w_on_off(e));
                            }
                            _ => {}
                        }

                        // Runtime catalog & TOC catalog
                        if style_depth == 1 {
                            match qname {
                                "w:name" => {
                                    let v = read_xml_attr(e, "w:val");
                                    cur_rt_style.name = v.clone();
                                    cur_toc_node.name = v;
                                }
                                "w:basedOn" => {
                                    let v = read_xml_attr(e, "w:val");
                                    cur_rt_style.based_on = v.clone();
                                    cur_toc_node.based_on = v;
                                }
                                _ => {}
                            }
                        } else {
                            if in_rt_ppr && (style_depth == 2 || in_rt_numpr) {
                                record_rt_ppr_elem(qname, e, in_rt_numpr, &mut cur_rt_style);
                            } else if in_rt_rpr && style_depth == 2 {
                                record_rt_rpr_elem(qname, e, &mut cur_rt_style);
                            }

                            if in_toc_tabs && style_depth == 3 && qname == "w:tab" {
                                record_toc_tab(e, &mut cur_toc_node);
                            } else if in_toc_rpr && style_depth == 2 && qname == "w:rFonts" {
                                record_toc_rfonts(
                                    e,
                                    &mut cur_toc_node.font_ascii,
                                    &mut cur_toc_node.font_hansi,
                                    &mut cur_toc_node.font_east_asia,
                                    &mut cur_toc_node.font_cs,
                                );
                            }
                        }
                    }
                }
                Ok(Event::End(ref e)) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == "mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }
                    let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                    if ln == "pPrChange" {
                        ppr_change_depth = ppr_change_depth.saturating_sub(1);
                        if in_style {
                            style_depth = style_depth.saturating_sub(1);
                        }
                        continue;
                    }
                    if ln == "rPrChange" {
                        rpr_change_depth = rpr_change_depth.saturating_sub(1);
                        if in_style {
                            style_depth = style_depth.saturating_sub(1);
                        }
                        continue;
                    }
                    if ppr_change_depth > 0 || rpr_change_depth > 0 {
                        if in_style {
                            style_depth = style_depth.saturating_sub(1);
                        }
                        continue;
                    }

                    if in_doc_defaults {
                        match qname {
                            "w:pPr" => default_ppr = false,
                            "w:rPr" => default_rpr = false,
                            "w:pPrDefault" => in_ppr_default = false,
                            "w:rPrDefault" => in_rpr_default = false,
                            "w:docDefaults" => in_doc_defaults = false,
                            _ => {}
                        }
                    } else if in_style {
                        if qname == "w:tblBorders" {
                            in_tbl_borders = false;
                        }
                        if qname == "w:pPr" && in_pag_ppr {
                            in_pag_ppr = false;
                        }
                        match qname {
                            "w:numPr" if in_rt_numpr => in_rt_numpr = false,
                            "w:tabs" if in_toc_tabs => in_toc_tabs = false,
                            "w:pPr" if style_depth == 2 => {
                                in_rt_ppr = false;
                                in_rt_numpr = false;
                                in_toc_ppr = false;
                                in_toc_tabs = false;
                            }
                            "w:rPr" if style_depth == 2 => {
                                in_rt_rpr = false;
                                in_toc_rpr = false;
                            }
                            _ => {}
                        }
                        style_depth = style_depth.saturating_sub(1);
                        if style_depth == 0 {
                            in_style = false;

                            // Finalize runtime catalog style
                            let finished = std::mem::take(&mut cur_rt_style);
                            if !finished.style_id.is_empty() {
                                if finished.is_default
                                    && finished.style_type == "paragraph"
                                    && rt_cat.default_paragraph_style_id.is_none()
                                {
                                    rt_cat.default_paragraph_style_id =
                                        Some(finished.style_id.clone());
                                }
                                rt_cat.styles.insert(finished.style_id.clone(), finished);
                            }

                            // Finalize pagination style
                            if let Some(id) = cur_pag_id.take() {
                                cache
                                    .pagination
                                    .styles
                                    .insert(id, std::mem::take(&mut cur_pag_node));
                            }
                            in_pag_ppr = false;

                            // Finalize bordered table style
                            if let Some(id) = cur_tbl_id.take()
                                && tbl_has_real_border
                            {
                                cache.bordered_table_styles.insert(id.to_ascii_lowercase());
                            }
                            in_tbl_borders = false;
                            tbl_has_real_border = false;

                            // Finalize TOC style
                            if cur_toc_is_para && !cur_toc_id.is_empty() {
                                cache.toc_catalog.styles.insert(
                                    std::mem::take(&mut cur_toc_id),
                                    std::mem::take(&mut cur_toc_node),
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        cache.runtime_catalog = rt_xml_ok.then_some(rt_cat);
        cache
    }
}

/// Single-pass parsed scan of `word/document.xml` shared across all lint rules
/// (`W001`, `FONT_PLATFORM_DRIFT`, `FONT_MOJIBAKE`, `FONT001`/`FONT002`, `CJK_LAYOUT_DRIFT`,
/// `PAG001`/`PAG002`, `ACR001`/`ACR002`, `SYM001`, format/numbering/layout rules,
/// `PAG_RESTART_CONTINUITY`/`PAG_SECTION_LINK`, `FIELD_UPDATE_ON_OPEN`, `WIN_NESTED_SDT`,
/// `WIN_MISSING_NOTES_PART`, `CITE_NAKED_SUPERSCRIPT`, and `FMT_SUPERSCRIPT_LEAK`).
pub struct LintXmlScan {
    w001_issues: Vec<LintIssue>,
    doc_font_acc: BTreeMap<String, FontAccum>,
    doc_used_rfonts: BTreeSet<String>,
    doc_mojibake: BTreeMap<String, MojibakeAccum>,
    cjk_stats: CjkLayoutStats,
    inline_para_pagination: Vec<InlineParaPagination>,
    nested_sdts: Vec<(Option<usize>, String)>,
    has_footnote_pr: bool,
    has_endnote_pr: bool,
    // Academic / Nature / Submission profile fields
    para_scans: HashMap<usize, ScannedParaFmt>,
    any_active_line_pitch: bool,
    linenum_issues: Vec<LintIssue>,
    fit_text_issues: Vec<LintIssue>,
    body_section_slots: Vec<crate::layout::SectPrSlot>,
    dirty_field_count: usize,
    first_dirty_para: Option<usize>,
    first_dirty_snippet: String,
    sup_paragraphs: Vec<ScannedSupParagraph>,
}

impl LintXmlScan {
    /// Scans `word/document.xml` in a single `quick_xml::Reader` pass for the given `profile`.
    pub fn scan(
        xml: &str,
        index: &DocumentIndex,
        styles: &StylesLintCache,
        profile: LintProfile,
    ) -> Self {
        record_doc_xml_scan();

        let include_academic = matches!(
            profile,
            LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
        );
        let bordered_tbl_styles = &styles.bordered_table_styles;

        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);

        let mut w001_issues: Vec<LintIssue> = Vec::new();
        let mut doc_font_acc: BTreeMap<String, FontAccum> = BTreeMap::new();
        let mut doc_used_rfonts: BTreeSet<String> = BTreeSet::new();
        let mut doc_mojibake: BTreeMap<String, MojibakeAccum> = BTreeMap::new();
        let mut cjk_stats = CjkLayoutStats::default();
        let mut inline_para_pagination: Vec<InlineParaPagination> =
            Vec::with_capacity(index.paragraphs.len());
        let mut nested_sdts: Vec<(Option<usize>, String)> = Vec::new();
        let mut has_footnote_pr = false;
        let mut has_endnote_pr = false;

        // Shared XML state
        let mut fallback_depth = 0usize;
        let mut p_stack: Vec<usize> = Vec::new();
        let mut next_para_idx = 0usize;
        let mut ppr_depth = 0usize;
        let mut ppr_change_depth = 0usize;
        let mut rpr_change_depth = 0usize;
        let mut sect_pr_change_depth = 0usize;
        let mut math_depth = 0usize;
        let mut del_depth = 0usize;
        let mut sdt_content_depth = 0usize;

        // Spacing + rFonts + CJK run state
        let mut run_stack: Vec<PendingRunScan> = Vec::new();
        let mut in_wt = false;
        let mut has_preserve = false;
        let mut wt_buf = String::new();
        let mut in_del_text = false;
        let mut del_text_buf = String::new();

        // Academic: dirty fields state
        let mut dirty_field_count = 0usize;
        let mut first_dirty_para: Option<usize> = None;
        let mut first_dirty_snippet = String::new();

        // Academic: body section slots state (mirrors layout::find_body_section_slots)
        let mut body_section_slots: Vec<crate::layout::SectPrSlot> = Vec::new();
        let mut in_body = false;
        let mut body_tbl_depth = 0usize;
        let mut body_p_depth = 0usize;
        let mut body_ppr_depth = 0usize;
        let mut body_next_para_idx = 0usize;
        let mut body_cur_top_para_idx: Option<usize> = None;
        let mut body_sect_depth = 0usize;
        let mut body_sect_start = 0usize;
        let mut body_sect_is_trailing = false;
        let mut body_sect_para_idx: Option<usize> = None;

        // Academic: format/numbering/layout scan state
        let mut para_scans: HashMap<usize, ScannedParaFmt> = if include_academic {
            HashMap::with_capacity(index.paragraphs.len())
        } else {
            HashMap::new()
        };
        let mut any_active_line_pitch = false;
        let mut linenum_issues: Vec<LintIssue> = Vec::new();
        let mut fit_text_issues: Vec<LintIssue> = Vec::new();
        let mut numpr_depth = 0usize;
        let mut fmt_sect_depth = 0usize;
        let mut cur_sect_has_linenum = false;
        let mut pending_borderless_tables: Vec<(Option<usize>, String)> = Vec::new();
        let mut pending_neg_anchors: Vec<(Option<usize>, i64, &'static str)> = Vec::new();
        let mut tbl_stack: Vec<PendingTableScan> = Vec::new();
        let mut tc_stack: Vec<PendingTcFitScan> = Vec::new();
        let mut tbl_pr_depth = 0usize;
        let mut tbl_borders_depth = 0usize;
        let mut anchor_depth = 0usize;
        let mut cur_anchor_axis: &'static str = "H";
        let mut in_pos_offset = false;
        let mut pos_offset_buf = String::new();
        let mut fmt_cur_run: Option<ScannedRunFmt> = None;
        let mut fmt_run_depth = 0usize;
        let mut fmt_in_run_rpr = false;
        let mut fmt_in_wt = false;
        let mut in_instr = false;
        let mut instr_buf = String::new();
        let mut fld_stack: Vec<bool> = Vec::new();
        let mut fld_wait_instr: Vec<bool> = Vec::new();

        let is_grid_style = |st: &str| {
            let low = st.trim().to_ascii_lowercase();
            bordered_tbl_styles.contains(&low) || low.contains("grid") || low.contains("网格")
        };

        let flush_section = |linenum_active: bool,
                             tables: &mut Vec<(Option<usize>, String)>,
                             anchors: &mut Vec<(Option<usize>, i64, &'static str)>,
                             out: &mut Vec<LintIssue>| {
            if linenum_active {
                for (p_idx, desc) in tables.drain(..) {
                    out.push(LintIssue {
                        code: "LAY_LINENUM_SUPPRESSED".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: p_idx,
                        message: format!(
                            "active <w:lnNumType> with multi-paragraph {desc} may suppress or desynchronize margin line numbers"
                        ),
                        snippet: desc,
                    });
                }
                for (p_idx, offset, axis) in anchors.drain(..) {
                    out.push(LintIssue {
                        code: "LAY_LINENUM_SUPPRESSED".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: p_idx,
                        message: format!(
                            "active <w:lnNumType> with floating <wp:anchor> negative {axis} offset (<wp:posOffset>{offset}</wp:posOffset>) encroaches on margin line numbers"
                        ),
                        snippet: format!("<wp:posOffset>{offset}</wp:posOffset>"),
                    });
                }
            } else {
                tables.clear();
                anchors.clear();
            }
        };

        // Academic: superscript scan state (mirrors wordx_cite::scan_superscript_findings_in_part)
        struct ActiveSupRun {
            start: usize,
            ignored: bool,
            is_superscript: bool,
            has_note_ref: bool,
            in_wt: bool,
            text: String,
        }
        struct TxbxStoryState {
            start: usize,
            prev_fld_simple_depth: usize,
            prev_math_depth: usize,
        }
        let balanced_fields = include_academic.then(|| BalancedFieldSpanIndex::new(index));
        let mut sup_paragraphs: Vec<ScannedSupParagraph> = if include_academic {
            Vec::with_capacity(index.paragraphs.len())
        } else {
            Vec::new()
        };
        let mut sup_para_stack: Vec<(usize, Option<String>, Vec<RunPiece>)> = Vec::new();
        let mut sup_ppr_depth = 0usize;
        let mut sup_math_depth = 0usize;
        let mut sup_del_depth = 0usize;
        let mut sup_fld_simple_depth = 0usize;
        let mut txbx_story_stack: Vec<TxbxStoryState> = Vec::new();
        let mut sup_run_stack: Vec<ActiveSupRun> = Vec::new();

        let push_non_sup_barrier = |stack: &mut Vec<(usize, Option<String>, Vec<RunPiece>)>| {
            if let Some((_, _, runs)) = stack.last_mut()
                && runs
                    .last()
                    .is_some_and(|r| r.is_superscript || !r.text.ends_with(char::is_whitespace))
            {
                runs.push(RunPiece {
                    text: " ".to_string(),
                    is_superscript: false,
                });
            }
        };

        let is_vert_align_superscript = |e: &quick_xml::events::BytesStart<'_>| -> bool {
            e.attributes().flatten().any(|a| {
                a.key.as_ref() == "w:val"
                    && wordx_span::decode_attr_value(&a)
                        .is_ok_and(|v| v.trim().eq_ignore_ascii_case("superscript"))
            })
        };

        loop {
            let ev_start = reader.buffer_position() as usize;
            let ev = reader.read_event();
            let ev_end = reader.buffer_position() as usize;

            match ev {
                Ok(Event::Eof) | Err(_) => break,
                Ok(Event::Start(ref e)) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == "mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }
                    let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                    let pr_change_depth = ppr_change_depth + rpr_change_depth;

                    // 1. Always-on rFonts tracking (used_rfonts, mojibake, drift, and academic fmt run)
                    if ln == "rFonts" && pr_change_depth == 0 {
                        let slots = extract_rfonts_slots(e);
                        if !slots.is_empty() {
                            for (slot_name, val) in &slots {
                                doc_used_rfonts.insert(val.clone());
                                if qname == "w:rFonts"
                                    && let Some(suggested) = detect_mojibake_font(val)
                                {
                                    let entry =
                                        doc_mojibake.entry(val.clone()).or_insert_with(|| {
                                            MojibakeAccum {
                                                suggested,
                                                occurrences: 0,
                                                first_para_idx: p_stack.last().copied(),
                                                first_snippet: format!(r#"w:{slot_name}="{val}""#),
                                            }
                                        });
                                    entry.occurrences += 1;
                                }
                            }
                            if qname == "w:rFonts" {
                                if include_academic && fmt_in_run_rpr && rpr_change_depth == 0 {
                                    if let Some(r) = fmt_cur_run.as_mut() {
                                        if let Some((_, f)) = slots
                                            .iter()
                                            .find(|(s, _)| *s == "ascii")
                                            .or_else(|| slots.iter().find(|(s, _)| *s == "hAnsi"))
                                        {
                                            r.font_ascii = Some(f.clone());
                                        }
                                        if let Some((_, ea)) =
                                            slots.iter().find(|(s, _)| *s == "eastAsia")
                                        {
                                            r.font_east_asia = Some(ea.clone());
                                        }
                                    }
                                }
                                let in_body_run_scope = ppr_depth == 0 && math_depth == 0;
                                if in_body_run_scope
                                    && let Some(cur_run) = run_stack
                                        .last_mut()
                                        .filter(|r| r.para_idx == p_stack.last().copied())
                                {
                                    if slots.iter().any(|(slot, _)| *slot == "eastAsia") {
                                        cur_run.has_east_asia = true;
                                    }
                                    cur_run.rfonts_entries.push(slots);
                                } else {
                                    commit_rfonts_slots(
                                        slots,
                                        p_stack.last().copied(),
                                        &mut doc_font_acc,
                                    );
                                }
                            }
                        }
                    }

                    // 2. Always-on structural & paragraph/run tracking
                    match qname {
                        "w:body" => {
                            if include_academic {
                                in_body = true;
                            }
                        }
                        "w:pPrChange" => ppr_change_depth += 1,
                        "w:rPrChange" => rpr_change_depth += 1,
                        "w:sectPrChange" => sect_pr_change_depth += 1,
                        "w:footnotePr" => has_footnote_pr = true,
                        "w:endnotePr" => has_endnote_pr = true,
                        "w:sdt" => {
                            if sdt_content_depth > 0 {
                                nested_sdts.push((
                                    p_stack.last().copied(),
                                    "<w:sdt> nested inside <w:sdtContent>".to_string(),
                                ));
                            }
                        }
                        "w:sdtContent" => sdt_content_depth += 1,
                        "w:p" => {
                            let idx = next_para_idx;
                            next_para_idx += 1;
                            p_stack.push(idx);
                            inline_para_pagination.push(InlineParaPagination::default());

                            if include_academic {
                                // Body section slot para tracking
                                if in_body {
                                    if body_p_depth == 0 {
                                        body_cur_top_para_idx = Some(body_next_para_idx);
                                    }
                                    body_next_para_idx += 1;
                                    body_p_depth += 1;
                                }
                                // Format/table para tracking
                                for t in &mut tbl_stack {
                                    t.para_count += 1;
                                    if t.first_para_idx.is_none() {
                                        t.first_para_idx = Some(idx);
                                    }
                                }
                                let mut info = ScannedParaFmt::default();
                                if fld_stack.iter().any(|&active| active) {
                                    info.in_zotero_bibl_field = true;
                                }
                                para_scans.insert(idx, info);

                                // Superscript para tracking
                                let mut p_id = None;
                                for attr in e.attributes().flatten() {
                                    if attr.key.local_name().as_ref() == "paraId"
                                        && let Ok(decoded) = wordx_span::decode_attr_value(&attr)
                                    {
                                        let t = decoded.trim();
                                        if !t.is_empty() {
                                            p_id = Some(t.to_string());
                                        }
                                    }
                                }
                                sup_para_stack.push((idx, p_id, Vec::new()));
                            }
                        }
                        "w:pPr" => {
                            if !p_stack.is_empty() && ppr_change_depth == 0 && rpr_change_depth == 0
                            {
                                ppr_depth += 1;
                            }
                            if include_academic {
                                if in_body && body_p_depth > 0 && ppr_change_depth == 0 {
                                    body_ppr_depth += 1;
                                }
                                if !sup_para_stack.is_empty() {
                                    sup_ppr_depth += 1;
                                }
                            }
                        }
                        "w:keepNext" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let Some(&p_idx) = p_stack.last()
                                && let Some(inline) = inline_para_pagination.get_mut(p_idx)
                            {
                                inline.keep_next = Some(parse_w_on_off(e));
                            }
                        }
                        "w:widowControl" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let Some(&p_idx) = p_stack.last()
                                && let Some(inline) = inline_para_pagination.get_mut(p_idx)
                            {
                                inline.widow_control = Some(parse_w_on_off(e));
                            }
                        }
                        "w:outlineLvl" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let (Some(&p_idx), Some(lvl)) = (
                                p_stack.last(),
                                read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok()),
                            ) {
                                if let Some(inline) = inline_para_pagination.get_mut(p_idx) {
                                    inline.outline_lvl = Some(lvl);
                                }
                                if include_academic && let Some(info) = para_scans.get_mut(&p_idx) {
                                    info.inline_outline_lvl = Some(lvl);
                                }
                            }
                        }
                        "m:oMath" | "m:oMathPara" => {
                            math_depth += 1;
                            if include_academic {
                                if sup_ppr_depth == 0 && sup_del_depth == 0 {
                                    push_non_sup_barrier(&mut sup_para_stack);
                                }
                                sup_math_depth += 1;
                            }
                        }
                        "w:del" | "w:moveFrom" => {
                            if ppr_depth == 0 {
                                del_depth += 1;
                            }
                            if include_academic && sup_ppr_depth == 0 {
                                sup_del_depth += 1;
                            }
                        }
                        "w:r" => {
                            if ppr_depth == 0 && math_depth == 0 {
                                run_stack.push(PendingRunScan {
                                    para_idx: p_stack.last().copied(),
                                    has_east_asia: false,
                                    has_visible_content: false,
                                    rfonts_entries: Vec::new(),
                                });
                            }
                            if include_academic {
                                if !p_stack.is_empty()
                                    && ppr_depth == 0
                                    && math_depth == 0
                                    && del_depth == 0
                                {
                                    if fmt_run_depth == 0 {
                                        fmt_cur_run = Some(ScannedRunFmt::default());
                                        fmt_in_run_rpr = false;
                                    }
                                    fmt_run_depth += 1;
                                }
                                sup_run_stack.push(ActiveSupRun {
                                    start: ev_start,
                                    ignored: sup_ppr_depth > 0 || sup_del_depth > 0,
                                    is_superscript: false,
                                    has_note_ref: false,
                                    in_wt: false,
                                    text: String::new(),
                                });
                            }
                        }
                        "w:docGrid" if sect_pr_change_depth == 0 => {
                            cjk_stats.has_doc_grid = true;
                            if include_academic && fmt_sect_depth == 1 {
                                let is_default = read_xml_attr(e, "w:type")
                                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("default"));
                                let has_pitch = read_xml_attr(e, "w:linePitch")
                                    .and_then(|v| v.trim().parse::<u64>().ok())
                                    .is_some_and(|p| p > 0);
                                if !is_default && has_pitch {
                                    any_active_line_pitch = true;
                                }
                            }
                        }
                        "w:t" => {
                            in_wt = true;
                            wt_buf.clear();
                            has_preserve = e.attributes().flatten().any(|a| {
                                a.key.as_ref() == "xml:space" && a.value.as_ref() == "preserve"
                            });
                            if include_academic {
                                if fmt_cur_run.is_some() {
                                    fmt_in_wt = true;
                                }
                                if sup_ppr_depth == 0
                                    && sup_del_depth == 0
                                    && let Some(r) = sup_run_stack.last_mut().filter(|r| !r.ignored)
                                {
                                    r.in_wt = true;
                                }
                            }
                        }
                        "w:delText" if !run_stack.is_empty() => {
                            in_del_text = true;
                            del_text_buf.clear();
                        }
                        "w:sym"
                        | "w:noBreakHyphen"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:pgNum"
                        | "w:ruby" => {
                            if let Some(cur_run) =
                                active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth)
                            {
                                cur_run.has_visible_content = true;
                            }
                            if include_academic
                                && matches!(qname, "w:footnoteReference" | "w:endnoteReference")
                                && let Some(r) = sup_run_stack.last_mut().filter(|r| !r.ignored)
                            {
                                r.has_note_ref = true;
                            }
                        }
                        _ if include_academic => match qname {
                            "w:tbl" => {
                                if in_body {
                                    body_tbl_depth += 1;
                                }
                                tbl_stack.push(PendingTableScan::default());
                            }
                            "w:tc" => tc_stack.push(PendingTcFitScan::default()),
                            "w:tcPr" if !tc_stack.is_empty() => {
                                if let Some(tc) = tc_stack.last_mut() {
                                    tc.tc_pr_depth += 1;
                                }
                            }
                            "w:tcPrChange"
                                if tc_stack.last().is_some_and(|tc| tc.tc_pr_depth > 0) =>
                            {
                                if let Some(tc) = tc_stack.last_mut() {
                                    tc.tc_pr_change_depth += 1;
                                }
                            }
                            "w:tcFitText"
                                if tc_stack.last().is_some_and(|tc| {
                                    tc.tc_pr_depth == 1 && tc.tc_pr_change_depth == 0
                                }) =>
                            {
                                if parse_xml_on_off(e)
                                    && let Some(tc) = tc_stack.last_mut()
                                {
                                    tc.has_tc_fit_text = true;
                                }
                            }
                            "w:tblPr" if !tbl_stack.is_empty() && p_stack.is_empty() => {
                                tbl_pr_depth += 1;
                            }
                            "w:tblBorders" if tbl_pr_depth > 0 => {
                                tbl_borders_depth += 1;
                                if let Some(t) = tbl_stack.last_mut() {
                                    t.tbl_borders_present = true;
                                }
                            }
                            "w:numPr" if ppr_depth == 1 && ppr_change_depth == 0 => {
                                numpr_depth += 1;
                            }
                            "w:sectPr" => {
                                // Body section slots
                                if in_body && sect_pr_change_depth == 0 && ppr_change_depth == 0 {
                                    if body_sect_depth == 0 {
                                        body_sect_start = ev_start;
                                        body_sect_is_trailing =
                                            body_p_depth == 0 && body_tbl_depth == 0;
                                        body_sect_para_idx = if body_ppr_depth > 0 {
                                            body_cur_top_para_idx
                                        } else {
                                            None
                                        };
                                    }
                                    body_sect_depth += 1;
                                }
                                // Format/layout section tracking
                                if fmt_sect_depth == 0 {
                                    cur_sect_has_linenum = false;
                                }
                                fmt_sect_depth += 1;
                            }
                            "w:lnNumType" if fmt_sect_depth == 1 && sect_pr_change_depth == 0 => {
                                let count_zero =
                                    read_xml_attr(e, "w:countBy").is_some_and(|v| v.trim() == "0");
                                if !count_zero {
                                    cur_sect_has_linenum = true;
                                }
                            }
                            "w:fldSimple" => {
                                if has_truthy_dirty_attr(e) {
                                    if dirty_field_count == 0 {
                                        first_dirty_para = p_stack.last().copied();
                                        first_dirty_snippet =
                                            xml[ev_start..ev_end].chars().take(120).collect();
                                    }
                                    dirty_field_count += 1;
                                }
                                if let Some(p_idx) = p_stack.last().copied()
                                    && read_xml_attr(e, "w:instr")
                                        .is_some_and(|s| s.contains("ZOTERO_BIBL"))
                                    && let Some(info) = para_scans.get_mut(&p_idx)
                                {
                                    info.in_zotero_bibl_field = true;
                                }
                                sup_fld_simple_depth += 1;
                            }
                            "w:fldChar" => {
                                if has_truthy_dirty_attr(e) {
                                    if dirty_field_count == 0 {
                                        first_dirty_para = p_stack.last().copied();
                                        first_dirty_snippet =
                                            xml[ev_start..ev_end].chars().take(120).collect();
                                    }
                                    dirty_field_count += 1;
                                }
                                if sup_ppr_depth == 0 && sup_del_depth == 0 {
                                    push_non_sup_barrier(&mut sup_para_stack);
                                }
                            }
                            "w:drawing" if sup_ppr_depth == 0 && sup_del_depth == 0 => {
                                push_non_sup_barrier(&mut sup_para_stack);
                            }
                            "w:txbxContent" => {
                                txbx_story_stack.push(TxbxStoryState {
                                    start: ev_start,
                                    prev_fld_simple_depth: sup_fld_simple_depth,
                                    prev_math_depth: sup_math_depth,
                                });
                                sup_fld_simple_depth = 0;
                                sup_math_depth = 0;
                            }
                            "w:vertAlign"
                                if sup_ppr_depth == 0
                                    && sup_del_depth == 0
                                    && rpr_change_depth == 0
                                    && sup_math_depth == 0 =>
                            {
                                if let Some(r) = sup_run_stack.last_mut().filter(|r| !r.ignored)
                                    && is_vert_align_superscript(e)
                                {
                                    r.is_superscript = true;
                                }
                            }
                            "w:rPr"
                                if fmt_cur_run.is_some()
                                    && fmt_run_depth == 1
                                    && rpr_change_depth == 0 =>
                            {
                                fmt_in_run_rpr = true;
                            }
                            "w:instrText" if !p_stack.is_empty() => {
                                in_instr = true;
                                instr_buf.clear();
                            }
                            "wp:anchor" => anchor_depth += 1,
                            "wp:positionH" if anchor_depth > 0 => cur_anchor_axis = "H",
                            "wp:positionV" if anchor_depth > 0 => cur_anchor_axis = "V",
                            "wp:posOffset" if anchor_depth > 0 => {
                                in_pos_offset = true;
                                pos_offset_buf.clear();
                            }
                            _ => apply_scan_leaf_props(
                                e,
                                ppr_depth,
                                ppr_change_depth,
                                numpr_depth,
                                fmt_in_run_rpr,
                                rpr_change_depth,
                                &p_stack,
                                &mut para_scans,
                                &mut fmt_cur_run,
                            ),
                        },
                        _ => {}
                    }
                }
                Ok(Event::Empty(ref e)) => {
                    if fallback_depth > 0 {
                        continue;
                    }
                    let qn = e.name();
                    let qname = qn.as_ref();
                    let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                    let pr_change_depth = ppr_change_depth + rpr_change_depth;

                    // 1. Always-on rFonts tracking
                    if ln == "rFonts" && pr_change_depth == 0 {
                        let slots = extract_rfonts_slots(e);
                        if !slots.is_empty() {
                            for (slot_name, val) in &slots {
                                doc_used_rfonts.insert(val.clone());
                                if qname == "w:rFonts"
                                    && let Some(suggested) = detect_mojibake_font(val)
                                {
                                    let entry =
                                        doc_mojibake.entry(val.clone()).or_insert_with(|| {
                                            MojibakeAccum {
                                                suggested,
                                                occurrences: 0,
                                                first_para_idx: p_stack.last().copied(),
                                                first_snippet: format!(r#"w:{slot_name}="{val}""#),
                                            }
                                        });
                                    entry.occurrences += 1;
                                }
                            }
                            if qname == "w:rFonts" {
                                if include_academic && fmt_in_run_rpr && rpr_change_depth == 0 {
                                    if let Some(r) = fmt_cur_run.as_mut() {
                                        if let Some((_, f)) = slots
                                            .iter()
                                            .find(|(s, _)| *s == "ascii")
                                            .or_else(|| slots.iter().find(|(s, _)| *s == "hAnsi"))
                                        {
                                            r.font_ascii = Some(f.clone());
                                        }
                                        if let Some((_, ea)) =
                                            slots.iter().find(|(s, _)| *s == "eastAsia")
                                        {
                                            r.font_east_asia = Some(ea.clone());
                                        }
                                    }
                                }
                                let in_body_run_scope = ppr_depth == 0 && math_depth == 0;
                                if in_body_run_scope
                                    && let Some(cur_run) = run_stack
                                        .last_mut()
                                        .filter(|r| r.para_idx == p_stack.last().copied())
                                {
                                    if slots.iter().any(|(slot, _)| *slot == "eastAsia") {
                                        cur_run.has_east_asia = true;
                                    }
                                    cur_run.rfonts_entries.push(slots);
                                } else {
                                    commit_rfonts_slots(
                                        slots,
                                        p_stack.last().copied(),
                                        &mut doc_font_acc,
                                    );
                                }
                            }
                        }
                    }

                    // 2. Always-on empty element handling
                    match qname {
                        "w:footnotePr" => has_footnote_pr = true,
                        "w:endnotePr" => has_endnote_pr = true,
                        "w:sdt" if sdt_content_depth > 0 => {
                            nested_sdts.push((
                                p_stack.last().copied(),
                                "<w:sdt/> nested inside <w:sdtContent>".to_string(),
                            ));
                        }
                        "w:p" => {
                            let idx = next_para_idx;
                            next_para_idx += 1;
                            inline_para_pagination.push(InlineParaPagination::default());
                            if include_academic {
                                if in_body {
                                    body_next_para_idx += 1;
                                }
                                for t in &mut tbl_stack {
                                    t.para_count += 1;
                                    if t.first_para_idx.is_none() {
                                        t.first_para_idx = Some(idx);
                                    }
                                }
                            }
                        }
                        "w:keepNext" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let Some(&p_idx) = p_stack.last()
                                && let Some(inline) = inline_para_pagination.get_mut(p_idx)
                            {
                                inline.keep_next = Some(parse_w_on_off(e));
                            }
                        }
                        "w:widowControl" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let Some(&p_idx) = p_stack.last()
                                && let Some(inline) = inline_para_pagination.get_mut(p_idx)
                            {
                                inline.widow_control = Some(parse_w_on_off(e));
                            }
                        }
                        "w:outlineLvl" if ppr_depth == 1 && ppr_change_depth == 0 => {
                            if let (Some(&p_idx), Some(lvl)) = (
                                p_stack.last(),
                                read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok()),
                            ) {
                                if let Some(inline) = inline_para_pagination.get_mut(p_idx) {
                                    inline.outline_lvl = Some(lvl);
                                }
                                if include_academic && let Some(info) = para_scans.get_mut(&p_idx) {
                                    info.inline_outline_lvl = Some(lvl);
                                }
                            }
                        }
                        "w:docGrid" if sect_pr_change_depth == 0 => {
                            cjk_stats.has_doc_grid = true;
                            if include_academic && fmt_sect_depth == 1 {
                                let is_default = read_xml_attr(e, "w:type")
                                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("default"));
                                let has_pitch = read_xml_attr(e, "w:linePitch")
                                    .and_then(|v| v.trim().parse::<u64>().ok())
                                    .is_some_and(|p| p > 0);
                                if !is_default && has_pitch {
                                    any_active_line_pitch = true;
                                }
                            }
                        }
                        "w:sym"
                        | "w:noBreakHyphen"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                        | "w:pgNum" => {
                            if let Some(cur_run) =
                                active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth)
                            {
                                cur_run.has_visible_content = true;
                            }
                            if include_academic
                                && matches!(qname, "w:footnoteReference" | "w:endnoteReference")
                                && let Some(r) = sup_run_stack.last_mut().filter(|r| !r.ignored)
                            {
                                r.has_note_ref = true;
                            }
                        }
                        _ if include_academic => match qname {
                            "w:sectPr"
                                if in_body
                                    && sect_pr_change_depth == 0
                                    && ppr_change_depth == 0
                                    && body_sect_depth == 0 =>
                            {
                                body_section_slots.push(crate::layout::SectPrSlot {
                                    span: ByteSpan {
                                        start: ev_start,
                                        end: ev_end,
                                    },
                                    is_body_trailing: body_p_depth == 0 && body_tbl_depth == 0,
                                    para_idx: if body_ppr_depth > 0 {
                                        body_cur_top_para_idx
                                    } else {
                                        None
                                    },
                                });
                            }
                            "w:tblStyle" if tbl_pr_depth > 0 => {
                                if let Some(t) = tbl_stack.last_mut() {
                                    t.tbl_style = read_xml_attr(e, "w:val");
                                }
                            }
                            "w:tblBorders" if tbl_pr_depth > 0 => {
                                if let Some(t) = tbl_stack.last_mut() {
                                    t.tbl_borders_present = true;
                                }
                            }
                            "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH"
                            | "w:insideV"
                                if tbl_borders_depth > 0 =>
                            {
                                if let Some(v) = read_xml_attr(e, "w:val") {
                                    let low = v.trim().to_ascii_lowercase();
                                    if !low.is_empty() && low != "none" && low != "nil" {
                                        if let Some(t) = tbl_stack.last_mut() {
                                            t.any_real_border = true;
                                        }
                                    }
                                }
                            }
                            "w:lnNumType" if fmt_sect_depth == 1 && sect_pr_change_depth == 0 => {
                                let count_zero =
                                    read_xml_attr(e, "w:countBy").is_some_and(|v| v.trim() == "0");
                                if !count_zero {
                                    cur_sect_has_linenum = true;
                                }
                            }
                            "w:fldChar" => {
                                if has_truthy_dirty_attr(e) {
                                    if dirty_field_count == 0 {
                                        first_dirty_para = p_stack.last().copied();
                                        first_dirty_snippet =
                                            xml[ev_start..ev_end].chars().take(120).collect();
                                    }
                                    dirty_field_count += 1;
                                }
                                if let Some(kind) = read_xml_attr(e, "w:fldCharType") {
                                    match kind.as_str() {
                                        "begin" => {
                                            fld_stack.push(false);
                                            fld_wait_instr.push(true);
                                        }
                                        "separate" => {
                                            if let Some(w) = fld_wait_instr.last_mut() {
                                                *w = false;
                                            }
                                            if fld_stack.last().copied() == Some(true)
                                                && let Some(&p_idx) = p_stack.last()
                                                && let Some(info) = para_scans.get_mut(&p_idx)
                                            {
                                                info.in_zotero_bibl_field = true;
                                            }
                                        }
                                        "end" => {
                                            fld_stack.pop();
                                            fld_wait_instr.pop();
                                        }
                                        _ => {}
                                    }
                                }
                                if sup_ppr_depth == 0 && sup_del_depth == 0 {
                                    push_non_sup_barrier(&mut sup_para_stack);
                                }
                            }
                            "w:fldSimple" => {
                                if has_truthy_dirty_attr(e) {
                                    if dirty_field_count == 0 {
                                        first_dirty_para = p_stack.last().copied();
                                        first_dirty_snippet =
                                            xml[ev_start..ev_end].chars().take(120).collect();
                                    }
                                    dirty_field_count += 1;
                                }
                            }
                            "m:oMath" | "m:oMathPara" | "w:drawing"
                                if sup_ppr_depth == 0 && sup_del_depth == 0 =>
                            {
                                push_non_sup_barrier(&mut sup_para_stack);
                            }
                            "w:vertAlign"
                                if sup_ppr_depth == 0
                                    && sup_del_depth == 0
                                    && rpr_change_depth == 0
                                    && sup_math_depth == 0 =>
                            {
                                if let Some(r) = sup_run_stack.last_mut().filter(|r| !r.ignored)
                                    && is_vert_align_superscript(e)
                                {
                                    r.is_superscript = true;
                                }
                            }
                            "w:tcFitText"
                                if tc_stack.last().is_some_and(|tc| {
                                    tc.tc_pr_depth == 1 && tc.tc_pr_change_depth == 0
                                }) =>
                            {
                                if parse_xml_on_off(e)
                                    && let Some(tc) = tc_stack.last_mut()
                                {
                                    tc.has_tc_fit_text = true;
                                }
                            }
                            _ => apply_scan_leaf_props(
                                e,
                                ppr_depth,
                                ppr_change_depth,
                                numpr_depth,
                                fmt_in_run_rpr,
                                rpr_change_depth,
                                &p_stack,
                                &mut para_scans,
                                &mut fmt_cur_run,
                            ),
                        },
                        _ => {}
                    }
                }
                Ok(Event::Text(ref e)) if fallback_depth == 0 => {
                    let t = e.xml10_content();
                    if in_wt {
                        wt_buf.push_str(&t);
                    } else if in_del_text {
                        del_text_buf.push_str(&t);
                    }
                    if include_academic {
                        if fmt_in_wt {
                            if let Some(r) = fmt_cur_run.as_mut() {
                                r.text.push_str(&t);
                            }
                        } else if in_instr {
                            instr_buf.push_str(&t);
                        } else if in_pos_offset {
                            pos_offset_buf.push_str(&t);
                        }
                        if sup_del_depth == 0
                            && let Some(r) =
                                sup_run_stack.last_mut().filter(|r| !r.ignored && r.in_wt)
                        {
                            r.text.push_str(&t);
                        }
                    }
                }
                Ok(Event::CData(ref e)) if fallback_depth == 0 => {
                    if include_academic
                        && sup_del_depth == 0
                        && let Some(r) = sup_run_stack.last_mut().filter(|r| !r.ignored && r.in_wt)
                    {
                        r.text.push_str(e.as_ref());
                    }
                }
                Ok(Event::GeneralRef(ref e)) if fallback_depth == 0 => {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        if in_wt {
                            wt_buf.push_str(&t);
                        } else if in_del_text {
                            del_text_buf.push_str(&t);
                        }
                        if include_academic {
                            if fmt_in_wt {
                                if let Some(r) = fmt_cur_run.as_mut() {
                                    r.text.push_str(&t);
                                }
                            } else if in_instr {
                                instr_buf.push_str(&t);
                            } else if in_pos_offset {
                                pos_offset_buf.push_str(&t);
                            }
                            if sup_del_depth == 0
                                && let Some(r) =
                                    sup_run_stack.last_mut().filter(|r| !r.ignored && r.in_wt)
                            {
                                r.text.push_str(&t);
                            }
                        }
                    }
                }
                Ok(Event::End(ref e)) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == "mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }
                    match qname {
                        "w:t" => {
                            if in_wt && !wt_buf.is_empty() {
                                if !wt_buf.trim().is_empty()
                                    && let Some(cur_run) = active_run_mut(
                                        &mut run_stack,
                                        &p_stack,
                                        ppr_depth,
                                        math_depth,
                                    )
                                {
                                    cur_run.has_visible_content = true;
                                }
                                let active =
                                    active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth);
                                let in_active_run = active.is_some() && del_depth == 0;
                                let run_has_east_asia = active.is_some_and(|r| r.has_east_asia);
                                handle_wt_text(
                                    &wt_buf,
                                    true,
                                    has_preserve,
                                    true,
                                    ppr_depth,
                                    math_depth,
                                    del_depth,
                                    in_active_run,
                                    run_has_east_asia,
                                    &p_stack,
                                    &mut w001_issues,
                                    Some(&mut cjk_stats),
                                );
                            }
                            in_wt = false;
                            wt_buf.clear();
                            has_preserve = false;
                            if include_academic {
                                fmt_in_wt = false;
                                if let Some(r) = sup_run_stack.last_mut() {
                                    r.in_wt = false;
                                }
                            }
                        }
                        "w:delText" => {
                            if in_del_text
                                && !del_text_buf.trim().is_empty()
                                && let Some(cur_run) =
                                    active_run_mut(&mut run_stack, &p_stack, ppr_depth, math_depth)
                            {
                                cur_run.has_visible_content = true;
                            }
                            in_del_text = false;
                            del_text_buf.clear();
                        }
                        "w:r" => {
                            if ppr_depth == 0
                                && math_depth == 0
                                && let Some(finished) = run_stack.pop()
                                && finished.has_visible_content
                            {
                                for slots in finished.rfonts_entries {
                                    commit_rfonts_slots(
                                        slots,
                                        finished.para_idx,
                                        &mut doc_font_acc,
                                    );
                                }
                            }
                            if include_academic {
                                if !p_stack.is_empty()
                                    && ppr_depth == 0
                                    && math_depth == 0
                                    && del_depth == 0
                                    && fmt_run_depth > 0
                                {
                                    fmt_run_depth -= 1;
                                    if fmt_run_depth == 0 {
                                        if let Some(r) = fmt_cur_run.take() {
                                            if r.text.chars().any(is_cjk_char)
                                                && let Some(tc) = tc_stack.last_mut()
                                                && tc.first_cjk_para_idx.is_none()
                                            {
                                                tc.first_cjk_para_idx = p_stack.last().copied();
                                                tc.first_cjk_snippet =
                                                    r.text.trim().chars().take(100).collect();
                                            }
                                            if let Some(&p_idx) = p_stack.last()
                                                && let Some(info) = para_scans.get_mut(&p_idx)
                                            {
                                                info.runs.push(r);
                                            }
                                        }
                                        fmt_in_run_rpr = false;
                                        fmt_in_wt = false;
                                    }
                                }
                                if let Some(r) = sup_run_stack.pop()
                                    && !r.ignored
                                    && !r.text.is_empty()
                                {
                                    let run_end = ev_end;
                                    let txbx_start = txbx_story_stack.last().map(|s| s.start);
                                    let in_balanced_field =
                                        balanced_fields.as_ref().is_some_and(|bf| {
                                            bf.contains_run(r.start, run_end, txbx_start)
                                        });
                                    let is_sup = r.is_superscript
                                        && !in_balanced_field
                                        && sup_fld_simple_depth == 0
                                        && sup_math_depth == 0
                                        && !r.has_note_ref;
                                    if let Some((_, _, runs)) = sup_para_stack.last_mut() {
                                        runs.push(RunPiece {
                                            text: r.text,
                                            is_superscript: is_sup,
                                        });
                                    }
                                }
                            }
                        }
                        "w:pPrChange" => {
                            ppr_change_depth = ppr_change_depth.saturating_sub(1);
                        }
                        "w:rPrChange" => {
                            rpr_change_depth = rpr_change_depth.saturating_sub(1);
                        }
                        "w:sectPrChange" => {
                            sect_pr_change_depth = sect_pr_change_depth.saturating_sub(1);
                        }
                        "w:pPr" => {
                            if !p_stack.is_empty() && ppr_change_depth == 0 && rpr_change_depth == 0
                            {
                                ppr_depth = ppr_depth.saturating_sub(1);
                            }
                            if include_academic {
                                if in_body && ppr_change_depth == 0 {
                                    body_ppr_depth = body_ppr_depth.saturating_sub(1);
                                }
                                if !sup_para_stack.is_empty() {
                                    sup_ppr_depth = sup_ppr_depth.saturating_sub(1);
                                }
                            }
                        }
                        "m:oMath" | "m:oMathPara" => {
                            math_depth = math_depth.saturating_sub(1);
                            if include_academic {
                                sup_math_depth = sup_math_depth.saturating_sub(1);
                            }
                        }
                        "w:del" | "w:moveFrom" => {
                            if ppr_depth == 0 {
                                del_depth = del_depth.saturating_sub(1);
                            }
                            if include_academic && sup_ppr_depth == 0 {
                                sup_del_depth = sup_del_depth.saturating_sub(1);
                            }
                        }
                        "w:sdtContent" => {
                            sdt_content_depth = sdt_content_depth.saturating_sub(1);
                        }
                        "w:p" => {
                            p_stack.pop();
                            if include_academic {
                                if in_body {
                                    body_p_depth = body_p_depth.saturating_sub(1);
                                    if body_p_depth == 0 {
                                        body_cur_top_para_idx = None;
                                    }
                                }
                                if let Some((para_idx, para_id, runs)) = sup_para_stack.pop() {
                                    sup_paragraphs.push(ScannedSupParagraph {
                                        para_idx,
                                        para_id,
                                        runs,
                                    });
                                }
                            }
                        }
                        _ if include_academic => match qname {
                            "w:body" => in_body = false,
                            "w:tblBorders" => {
                                tbl_borders_depth = tbl_borders_depth.saturating_sub(1);
                            }
                            "w:tblPr" if tbl_pr_depth > 0 && p_stack.is_empty() => {
                                tbl_pr_depth = tbl_pr_depth.saturating_sub(1);
                            }
                            "w:tcPrChange"
                                if tc_stack.last().is_some_and(|tc| tc.tc_pr_change_depth > 0) =>
                            {
                                if let Some(tc) = tc_stack.last_mut() {
                                    tc.tc_pr_change_depth = tc.tc_pr_change_depth.saturating_sub(1);
                                }
                            }
                            "w:tcPr" if tc_stack.last().is_some_and(|tc| tc.tc_pr_depth > 0) => {
                                if let Some(tc) = tc_stack.last_mut() {
                                    tc.tc_pr_depth = tc.tc_pr_depth.saturating_sub(1);
                                }
                            }
                            "w:tc" => {
                                if let Some(tc) = tc_stack.pop()
                                    && tc.has_tc_fit_text
                                    && let Some(p_idx) = tc.first_cjk_para_idx
                                {
                                    fit_text_issues.push(LintIssue {
                                        code: "CJK_TABLE_FIT_TEXT".to_string(),
                                        severity: LintSeverity::Warning,
                                        para_idx: Some(p_idx),
                                        message: "table cell contains <w:tcFitText/> alongside CJK text, causing character squishing/overlap; clear with `wordx table props --fit-text false` (and `wordx format text --clear-char-spacing` if character spacing/scaling persists)".to_string(),
                                        snippet: tc.first_cjk_snippet,
                                    });
                                }
                            }
                            "w:tbl" => {
                                if in_body {
                                    body_tbl_depth = body_tbl_depth.saturating_sub(1);
                                }
                                if let Some(t) = tbl_stack.pop() {
                                    let borderless = if t.tbl_borders_present {
                                        !t.any_real_border
                                    } else {
                                        !t.tbl_style.as_deref().is_some_and(&is_grid_style)
                                    };
                                    if borderless && t.para_count >= 2 {
                                        pending_borderless_tables.push((
                                            t.first_para_idx,
                                            format!(
                                                "borderless layout table ({} paragraphs)",
                                                t.para_count
                                            ),
                                        ));
                                    }
                                }
                            }
                            "w:sectPr" => {
                                if in_body
                                    && sect_pr_change_depth == 0
                                    && ppr_change_depth == 0
                                    && body_sect_depth > 0
                                {
                                    body_sect_depth -= 1;
                                    if body_sect_depth == 0 {
                                        body_section_slots.push(crate::layout::SectPrSlot {
                                            span: ByteSpan {
                                                start: body_sect_start,
                                                end: ev_end,
                                            },
                                            is_body_trailing: body_sect_is_trailing,
                                            para_idx: body_sect_para_idx,
                                        });
                                    }
                                }
                                fmt_sect_depth = fmt_sect_depth.saturating_sub(1);
                                if fmt_sect_depth == 0 {
                                    flush_section(
                                        cur_sect_has_linenum,
                                        &mut pending_borderless_tables,
                                        &mut pending_neg_anchors,
                                        &mut linenum_issues,
                                    );
                                    cur_sect_has_linenum = false;
                                }
                            }
                            "wp:posOffset" if in_pos_offset => {
                                in_pos_offset = false;
                                if let Ok(val) = pos_offset_buf.trim().parse::<i64>()
                                    && val < 0
                                {
                                    pending_neg_anchors.push((
                                        p_stack.last().copied(),
                                        val,
                                        cur_anchor_axis,
                                    ));
                                }
                                pos_offset_buf.clear();
                            }
                            "wp:anchor" => anchor_depth = anchor_depth.saturating_sub(1),
                            "w:instrText" if in_instr => {
                                in_instr = false;
                                if instr_buf.contains("ZOTERO_BIBL")
                                    && fld_wait_instr.last().copied() == Some(true)
                                    && let Some(flag) = fld_stack.last_mut()
                                {
                                    *flag = true;
                                }
                                instr_buf.clear();
                            }
                            "w:rPr"
                                if fmt_cur_run.is_some()
                                    && fmt_run_depth == 1
                                    && rpr_change_depth == 0 =>
                            {
                                fmt_in_run_rpr = false;
                            }
                            "w:numPr" if ppr_change_depth == 0 => {
                                numpr_depth = numpr_depth.saturating_sub(1);
                            }
                            "w:fldSimple" => {
                                sup_fld_simple_depth = sup_fld_simple_depth.saturating_sub(1);
                            }
                            "w:txbxContent" => {
                                if let Some(prev) = txbx_story_stack.pop() {
                                    sup_fld_simple_depth = prev.prev_fld_simple_depth;
                                    sup_math_depth = prev.prev_math_depth;
                                }
                            }
                            "w:drawing" if sup_ppr_depth == 0 && sup_del_depth == 0 => {
                                push_non_sup_barrier(&mut sup_para_stack);
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        Self {
            w001_issues,
            doc_font_acc,
            doc_used_rfonts,
            doc_mojibake,
            cjk_stats,
            inline_para_pagination,
            nested_sdts,
            has_footnote_pr,
            has_endnote_pr,
            para_scans,
            any_active_line_pitch,
            linenum_issues,
            fit_text_issues,
            body_section_slots,
            dirty_field_count,
            first_dirty_para,
            first_dirty_snippet,
            sup_paragraphs,
        }
    }
}

/// Runs all lint checks including numbering font sync (`NUM_FONT_DESYNC`),
/// duplicate/reset heading numbering (`NUM_DUPLICATE_HEADING`), and `FIELD_UPDATE_ON_OPEN`
/// when `word/numbering.xml` and/or `word/settings.xml` are supplied.
pub fn lint_document_with_settings(
    xml: &str,
    styles_xml: Option<&str>,
    numbering_xml: Option<&str>,
    settings_xml: Option<&str>,
    index: &DocumentIndex,
    profile: LintProfile,
) -> Vec<LintIssue> {
    let styles_cache = StylesLintCache::parse(styles_xml);
    let xml_scan = LintXmlScan::scan(xml, index, &styles_cache, profile);
    lint_document_with_scan(
        xml,
        numbering_xml,
        settings_xml,
        index,
        &styles_cache,
        &xml_scan,
        profile,
    )
}

/// Runs all lint checks using pre-built [`StylesLintCache`] and [`LintXmlScan`] passes
/// so `word/document.xml` and `word/styles.xml` are not re-parsed.
pub fn lint_document_with_scan(
    xml: &str,
    numbering_xml: Option<&str>,
    settings_xml: Option<&str>,
    index: &DocumentIndex,
    styles: &StylesLintCache,
    scan: &LintXmlScan,
    profile: LintProfile,
) -> Vec<LintIssue> {
    let mut issues = Vec::new();

    if !index.ignorable_ok {
        issues.push(LintIssue {
            code: "W000".to_string(),
            severity: LintSeverity::Error,
            para_idx: None,
            message: format!(
                "mc:Ignorable references undeclared prefixes: {}",
                index.missing_ignorable_prefixes.join(", ")
            ),
            snippet: index
                .root_open_tag_span
                .slice(xml)
                .chars()
                .take(120)
                .collect(),
        });
    }

    // W001 run-boundary spacing from single-pass LintXmlScan.
    issues.extend(scan.w001_issues.iter().cloned());

    // W002: Citation integrity gate.
    let cite_rep = validate_citations(xml, index);
    for err in cite_rep.errors {
        issues.push(LintIssue {
            code: "W002".to_string(),
            severity: LintSeverity::Error,
            para_idx: err.para_idx,
            message: err.message,
            snippet: err.snippet,
        });
    }

    // W003 & W007: OMML slash degradation and illegal revision wrapping / orphan math.
    for m in &index.math_spans {
        if m.contains_slash_text {
            issues.push(LintIssue {
                code: "W003".to_string(),
                severity: LintSeverity::Warning,
                para_idx: m.para_idx,
                message: "slash '/' inside <m:t>; prefer stacked <m:f> fraction".to_string(),
                snippet: m.span.slice(xml).chars().take(100).collect(),
            });
        }
        if m.wrapped_in_revision {
            issues.push(LintIssue {
                code: "W007".to_string(),
                severity: LintSeverity::Error,
                para_idx: m.para_idx,
                message: "<m:oMath> wrapped directly inside <w:ins>/<w:del>".to_string(),
                snippet: m.span.slice(xml).chars().take(100).collect(),
            });
        }
        for omml_issue in wordx_omml::lint_omml(m.span.slice(xml)) {
            if omml_issue.code == "OMML001" {
                continue;
            }
            issues.push(LintIssue {
                code: omml_issue.code,
                severity: LintSeverity::Warning,
                para_idx: m.para_idx,
                message: omml_issue.message,
                snippet: omml_issue.snippet,
            });
        }
    }

    // Degraded QUOTE equationxml field fallbacks and legacy compatibilityMode <= 12.
    check_compat_and_degraded_quote(xml, settings_xml, index, &mut issues);

    if matches!(
        profile,
        LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
    ) {
        let re_year_hyphen = year_hyphen_regex();
        let re_ascii_neg = ascii_neg_regex();
        let re_upper_p = upper_p_regex();
        let bib_field_paras = collect_bibliography_field_para_indices(index);
        let styles_info = &styles.pagination;

        for p in &index.paragraphs {
            // SUB001: Hidden text (<w:vanish/> / <w:webHidden/>) leak check.
            if p.has_hidden_text {
                issues.push(LintIssue {
                    code: "SUB001".to_string(),
                    severity: LintSeverity::Error,
                    para_idx: Some(p.index),
                    message: "hidden text (<w:vanish/> or <w:webHidden/>) found; run `wordx sanitize --strip-hidden` before submission".to_string(),
                    snippet: p.final_text.trim().chars().take(100).collect(),
                });
            }

            let text = p.final_text.trim();
            if text.is_empty() {
                continue;
            }

            // Orphan math check: paragraph had deletions, final text has no alphanumeric chars, yet keeps math.
            if p.has_revisions
                && p.has_math
                && !p.original_text.trim().is_empty()
                && !text.chars().any(|c| c.is_alphanumeric())
            {
                issues.push(LintIssue {
                    code: "W007".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message:
                        "possible orphan <m:oMath> left outside <w:del> after sentence deletion"
                            .to_string(),
                    snippet: p.original_text.chars().take(100).collect(),
                });
            }

            // W004: Em-dash (U+2014) in academic prose.
            if text.contains('—') {
                issues.push(LintIssue {
                    code: "W004".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message: "em-dash '—' found in prose; use commas or parentheses".to_string(),
                    snippet: text.chars().take(100).collect(),
                });
            }

            // W005: ASCII hyphen in year ranges or negative numbers.
            if text.contains('-') {
                let is_bib_para = bib_field_paras.contains(&p.index)
                    || is_reference_or_bibliography_style_para(p, styles_info);
                if !is_bib_para
                    && let Some(re) = re_year_hyphen
                    && let Some(m) = re
                        .find_iter(text)
                        .find(|m| !is_preceded_by_page_range_marker(&text[..m.start()]))
                {
                    issues.push(LintIssue {
                        code: "W005".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: Some(p.index),
                        message: "ASCII hyphen '-' in year range; use En-dash '–' (U+2013)"
                            .to_string(),
                        snippet: m.as_str().to_string(),
                    });
                }
                if let Some(re) = re_ascii_neg
                    && let Some(cap) = re.captures(text)
                {
                    if let Some(m) = cap.get(1) {
                        issues.push(LintIssue {
                            code: "W005".to_string(),
                            severity: LintSeverity::Warning,
                            para_idx: Some(p.index),
                            message: "ASCII hyphen '-' used for negative number; use Minus Sign '−' (U+2212)".to_string(),
                            snippet: m.as_str().to_string(),
                        });
                    }
                }
            }

            // W006: Uppercase P < 0.05 / P = 0.01 statistical p-value.
            if text.contains('P')
                && let Some(re) = re_upper_p
                && let Some(m) = re.find(text)
            {
                issues.push(LintIssue {
                    code: "W006".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message:
                        "uppercase 'P' used in probability expression; use lowercase italic 'p'"
                            .to_string(),
                    snippet: m.as_str().to_string(),
                });
            }
        }

        if scan.cjk_stats.total_cjk_chars >= 20 {
            if !scan.cjk_stats.has_doc_grid {
                issues.push(LintIssue {
                    code: "CJK_LAYOUT_DRIFT".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: None,
                    message: "document contains >= 20 CJK characters without <w:docGrid> in <w:sectPr>; run `wordx format page --doc-grid lines-and-chars`".to_string(),
                    snippet: format!("cjk_chars={}", scan.cjk_stats.total_cjk_chars),
                });
            }
            if scan.cjk_stats.cjk_runs_missing_east_asia > 0 {
                issues.push(LintIssue {
                    code: "CJK_LAYOUT_DRIFT".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: scan.cjk_stats.first_missing_para,
                    message: format!(
                        "{} CJK text run(s) lack w:eastAsia font attribute; run `wordx format text --east-asia 宋体`",
                        scan.cjk_stats.cjk_runs_missing_east_asia
                    ),
                    snippet: scan.cjk_stats.first_missing_snippet.clone(),
                });
            }
        }

        // SUB002: Unaccepted Track Changes leak gate.
        let rev = &index.revision_stats;
        let has_revs = rev.ins_count > 0
            || rev.del_count > 0
            || rev.move_from_count > 0
            || rev.move_to_count > 0
            || rev.tbl_grid_change_count > 0
            || index.paragraphs.iter().any(|p| p.has_revisions);
        if has_revs {
            let first_rev_p = index.paragraphs.iter().find(|p| p.has_revisions);
            issues.push(LintIssue {
                code: "SUB002".to_string(),
                severity: LintSeverity::Error,
                para_idx: first_rev_p.map(|p| p.index),
                message: format!(
                    "unaccepted revisions present (ins: {}, del: {}, moveFrom: {}, moveTo: {}, tblGridChange: {}); accept or reject before submission",
                    rev.ins_count,
                    rev.del_count,
                    rev.move_from_count,
                    rev.move_to_count,
                    rev.tbl_grid_change_count
                ),
                snippet: first_rev_p
                    .map(|p| p.original_text.chars().take(100).collect())
                    .unwrap_or_default(),
            });
        }

        // SUB003: Remaining comment anchors leak gate.
        if !index.comment_refs.is_empty() || index.paragraphs.iter().any(|p| p.has_comments) {
            let first_para = index
                .comment_refs
                .iter()
                .find_map(|c| c.para_idx)
                .or_else(|| {
                    index
                        .paragraphs
                        .iter()
                        .find(|p| p.has_comments)
                        .map(|p| p.index)
                });
            issues.push(LintIssue {
                code: "SUB003".to_string(),
                severity: LintSeverity::Error,
                para_idx: first_para,
                message: format!(
                    "{} comment anchor(s) remain in document; strip comments before submission",
                    index.comment_refs.len()
                ),
                snippet: format!("comment_refs={}", index.comment_refs.len()),
            });
        }

        // CITE_NAKED_SUPERSCRIPT & FMT_SUPERSCRIPT_LEAK: evaluate pre-scanned superscript runs.
        for finding in evaluate_superscript_findings_from_runs(
            "word/document.xml",
            xml,
            index,
            &scan.sup_paragraphs,
        ) {
            let (code, message) = match finding.kind {
                SuperscriptIssueKind::NakedCitation => (
                    "CITE_NAKED_SUPERSCRIPT",
                    format!("{} ('{}')", finding.reason, finding.text),
                ),
                SuperscriptIssueKind::SuperscriptLeak => (
                    "FMT_SUPERSCRIPT_LEAK",
                    format!("{}: '{}'", finding.reason, finding.text.trim()),
                ),
            };
            issues.push(LintIssue {
                code: code.to_string(),
                severity: LintSeverity::Warning,
                para_idx: finding.para_idx,
                message,
                snippet: finding.snippet,
            });
        }

        // ACR001 / ACR002 / SYM001: acronym bounce-back, bureaucratic parenthetical plurals,
        // and duplicate parenthetical symbol re-definitions.
        check_academic_nomenclature_rules_with_scan(
            xml,
            index,
            &styles.pagination,
            &scan.inline_para_pagination,
            &mut issues,
        );

        // FMT_STRAY_OUTLINE_LVL / FMT_HIDDEN_ALL_CAPS / CJK_LAYOUT_DRIFT (bib snapToGrid) /
        // LAY_LINENUM_SUPPRESSED / NUM_FONT_DESYNC / NUM_DUPLICATE_HEADING.
        check_format_numbering_and_layout_rules_with_scan(
            xml,
            numbering_xml,
            index,
            styles,
            scan,
            &mut issues,
        );

        // PAG_RESTART_CONTINUITY / PAG_SECTION_LINK: multi-section page numbering & link-to-previous audit.
        if let Ok(pag_findings) =
            crate::layout::audit_section_page_numbering_with_slots(xml, &scan.body_section_slots)
        {
            for f in pag_findings {
                issues.push(LintIssue {
                    code: f.code,
                    severity: LintSeverity::Warning,
                    para_idx: f.para_idx,
                    message: f.message,
                    snippet: f.snippet,
                });
            }
        }

        // FIELD_UPDATE_ON_OPEN: settings.xml <w:updateFields> or document.xml w:dirty="true"/"1".
        if let Some(sxml) = settings_xml {
            issues.extend(lint_settings_update_fields(sxml, profile));
        }
        emit_dirty_fields_on_open(
            scan.dirty_field_count,
            scan.first_dirty_para,
            &scan.first_dirty_snippet,
            &mut issues,
        );
    }

    // Cross-platform font drift check (using accumulated document + styles fonts).
    let font_acc = merge_font_acc(&scan.doc_font_acc, &styles.font_acc);
    let font_audit = finalize_font_audit(font_acc);
    issues.extend(font_audit.drift_warnings);

    // FONT_MOJIBAKE: UTF-8-as-GBK garbled CJK font names in document.xml / styles.xml.
    issues.extend(finalize_mojibake_issues_ref(
        "word/document.xml",
        &scan.doc_mojibake,
    ));
    if styles.has_styles_xml {
        issues.extend(finalize_mojibake_issues_ref(
            "word/styles.xml",
            &styles.mojibake,
        ));
    }

    // PAG001 / PAG002: Heading keepNext and widow/orphan control checks resolving styles.xml basedOn chains.
    check_pagination_rules_with_scan(
        index,
        &styles.pagination,
        &scan.inline_para_pagination,
        &mut issues,
    );

    // XREF001: Broken REF / PAGEREF bookmark targets.
    for entry in crate::xref::list_xrefs(index) {
        if entry.broken {
            issues.push(LintIssue {
                code: "XREF001".to_string(),
                severity: LintSeverity::Error,
                para_idx: entry.para_index,
                message: format!(
                    "broken {} field: bookmark target '{}' does not exist",
                    entry.kind, entry.target
                ),
                snippet: if entry.display_text.is_empty() {
                    format!("{} {}", entry.kind, entry.target)
                } else {
                    entry.display_text
                },
            });
        }
    }

    // XREF002: Unreferenced / orphan figure, table, or equation captions.
    for orphan in crate::xref::find_orphan_captions(xml, index) {
        issues.push(LintIssue {
            code: "XREF002".to_string(),
            severity: LintSeverity::Warning,
            para_idx: Some(orphan.para_idx),
            message: format!(
                "orphan {} caption '{}' has no cross-reference in body prose",
                orphan.kind, orphan.label
            ),
            snippet: orphan.snippet,
        });
    }

    // Word-for-Windows refusal trigger (c): nested <w:sdt> inside <w:sdtContent>.
    for (para_idx, snippet) in &scan.nested_sdts {
        issues.push(LintIssue {
            code: "WIN_NESTED_SDT".to_string(),
            severity: LintSeverity::Error,
            para_idx: *para_idx,
            message: "word/document.xml: nested <w:sdt> inside <w:sdtContent> (Word for Windows refuses to open)".to_string(),
            snippet: snippet.clone(),
        });
    }

    issues
}

fn is_degraded_quote_equation_field(f: &wordx_span::FieldSpan, xml: &str) -> bool {
    let instr_lower = f.instr_text.to_ascii_lowercase();
    let has_quote_kw = instr_lower.split_whitespace().any(|tok| tok == "quote");
    if !has_quote_kw {
        return false;
    }
    if instr_lower.contains("equationxml") {
        return true;
    }
    f.full_span
        .slice(xml)
        .to_ascii_lowercase()
        .contains("equationxml")
}

fn check_compat_and_degraded_quote(
    xml: &str,
    settings_xml: Option<&str>,
    index: &DocumentIndex,
    issues: &mut Vec<LintIssue>,
) {
    let mut has_degraded_quote = false;
    for f in &index.fields {
        if is_degraded_quote_equation_field(f, xml) {
            has_degraded_quote = true;
            issues.push(LintIssue {
                code: "OMML_DEGRADED_QUOTE".to_string(),
                severity: LintSeverity::Warning,
                para_idx: f.para_idx,
                message: "field contains degraded Word equation fallback (QUOTE + equationxml); upgrade compatibilityMode to 15 via `wordx format compat <file> --mode 15` and re-save/re-render equations as native OMML".to_string(),
                snippet: f.instr_text.trim().chars().take(120).collect(),
            });
        }
    }

    if let Some(sxml) = settings_xml
        && let Some(mode) = wordx_span::settings::parse_compatibility_mode(sxml)
        && mode <= 12
        && (!index.math_spans.is_empty() || has_degraded_quote)
    {
        issues.push(LintIssue {
            code: "COMPAT_LEGACY_MODE".to_string(),
            severity: LintSeverity::Warning,
            para_idx: None,
            message: format!(
                "word/settings.xml sets legacy compatibilityMode={mode} (<= 12) while document contains equations; Word may degrade OMML to QUOTE/VML fallbacks — upgrade to compatibilityMode=15 via `wordx format compat <file> --mode 15`"
            ),
            snippet: format!("compatibilityMode={mode}"),
        });
    }
}

fn find_nested_sdts_in_xml(xml: &str) -> Vec<(Option<usize>, String)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut hits = Vec::new();
    let mut fallback_depth = 0usize;
    let mut sdt_content_depth = 0usize;
    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    "w:sdt" => {
                        if sdt_content_depth > 0 {
                            hits.push((
                                p_stack.last().copied(),
                                "<w:sdt> nested inside <w:sdtContent>".to_string(),
                            ));
                        }
                    }
                    "w:sdtContent" => {
                        sdt_content_depth += 1;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:sdt" if sdt_content_depth > 0 => {
                        hits.push((
                            p_stack.last().copied(),
                            "<w:sdt/> nested inside <w:sdtContent>".to_string(),
                        ));
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 {
                    match qn.as_ref() {
                        "w:p" => {
                            p_stack.pop();
                        }
                        "w:sdtContent" => {
                            sdt_content_depth = sdt_content_depth.saturating_sub(1);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    hits
}

fn scan_note_pr_presence(xml: &str) -> (bool, bool) {
    let mut reader = Reader::from_str(xml);
    let mut fallback_depth = 0usize;
    let mut has_footnote_pr = false;
    let mut has_endnote_pr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth == 0 {
                    match qn.as_ref() {
                        "w:footnotePr" => has_footnote_pr = true,
                        "w:endnotePr" => has_endnote_pr = true,
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(ref e)) if fallback_depth == 0 => match e.name().as_ref() {
                "w:footnotePr" => has_footnote_pr = true,
                "w:endnotePr" => has_endnote_pr = true,
                _ => {}
            },
            Ok(Event::End(ref e)) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth = fallback_depth.saturating_sub(1);
            }
            _ => {}
        }
        if has_footnote_pr && has_endnote_pr {
            break;
        }
    }

    (has_footnote_pr, has_endnote_pr)
}

fn count_num_pic_bullets(numbering_xml: &str) -> usize {
    let mut reader = Reader::from_str(numbering_xml);
    let mut fallback_depth = 0usize;
    let mut count = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if fallback_depth == 0 && qn.as_ref() == "w:numPicBullet" {
                    count += 1;
                }
            }
            Ok(Event::Empty(ref e))
                if fallback_depth == 0 && e.name().as_ref() == "w:numPicBullet" =>
            {
                count += 1;
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth = fallback_depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    count
}

fn has_mark_as_final_true(custom_xml: &str) -> bool {
    let Ok((props, _)) = crate::meta::parse_custom_properties(custom_xml) else {
        return false;
    };
    props
        .get("_MarkAsFinal")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1"))
}

/// Detects OOXML structural triggers that cause Microsoft Word for Windows to refuse
/// opening the document:
/// - `<w:footnotePr>` / `<w:endnotePr>` when `word/footnotes.xml` / `word/endnotes.xml` is missing.
/// - `_MarkAsFinal=true` in `docProps/custom.xml` combined with `>= 2` `<w:numPicBullet>`
///   elements in `word/numbering.xml`.
/// - Nested `<w:sdt>` inside `<w:sdtContent>` (checked on `extra_story_parts`, and on
///   `doc_xml` when `check_doc_nested_sdt` is `true`).
pub fn lint_word_windows_refusal_parts(
    package_parts: &[String],
    doc_xml: &str,
    settings_xml: Option<&str>,
    numbering_xml: Option<&str>,
    custom_xml: Option<&str>,
    extra_story_parts: &[(&str, &str)],
    check_doc_nested_sdt: bool,
) -> Vec<LintIssue> {
    record_doc_xml_scan();
    let (doc_has_fn_pr, doc_has_en_pr) = scan_note_pr_presence(doc_xml);
    let doc_nested_sdts = if check_doc_nested_sdt {
        record_doc_xml_scan();
        find_nested_sdts_in_xml(doc_xml)
    } else {
        Vec::new()
    };
    lint_word_windows_refusal_parts_inner(
        package_parts,
        doc_has_fn_pr,
        doc_has_en_pr,
        settings_xml,
        numbering_xml,
        custom_xml,
        extra_story_parts,
        check_doc_nested_sdt.then_some(&doc_nested_sdts),
    )
}

/// Same as [`lint_word_windows_refusal_parts`], reusing `<w:footnotePr>`, `<w:endnotePr>`,
/// and nested `<w:sdt>` results from a pre-built [`LintXmlScan`] without re-scanning `doc_xml`.
#[allow(clippy::too_many_arguments)]
pub fn lint_word_windows_refusal_parts_with_scan(
    package_parts: &[String],
    settings_xml: Option<&str>,
    numbering_xml: Option<&str>,
    custom_xml: Option<&str>,
    extra_story_parts: &[(&str, &str)],
    check_doc_nested_sdt: bool,
    scan: &LintXmlScan,
) -> Vec<LintIssue> {
    lint_word_windows_refusal_parts_inner(
        package_parts,
        scan.has_footnote_pr,
        scan.has_endnote_pr,
        settings_xml,
        numbering_xml,
        custom_xml,
        extra_story_parts,
        check_doc_nested_sdt.then_some(&scan.nested_sdts),
    )
}

#[allow(clippy::too_many_arguments)]
fn lint_word_windows_refusal_parts_inner(
    package_parts: &[String],
    doc_has_fn_pr: bool,
    doc_has_en_pr: bool,
    settings_xml: Option<&str>,
    numbering_xml: Option<&str>,
    custom_xml: Option<&str>,
    extra_story_parts: &[(&str, &str)],
    doc_nested_sdts: Option<&[(Option<usize>, String)]>,
) -> Vec<LintIssue> {
    let mut issues = Vec::new();

    let has_footnotes_part = package_parts.iter().any(|p| p == "word/footnotes.xml");
    let has_endnotes_part = package_parts.iter().any(|p| p == "word/endnotes.xml");

    let mut push_note_pr = |part_name: &str, has_fn_pr: bool, has_en_pr: bool| {
        if has_fn_pr && !has_footnotes_part {
            issues.push(LintIssue {
                code: "WIN_MISSING_NOTES_PART".to_string(),
                severity: LintSeverity::Error,
                para_idx: None,
                message: format!(
                    "{part_name} declares <w:footnotePr> but word/footnotes.xml is missing from the package (Word for Windows refuses to open)"
                ),
                snippet: "<w:footnotePr>".to_string(),
            });
        }
        if has_en_pr && !has_endnotes_part {
            issues.push(LintIssue {
                code: "WIN_MISSING_NOTES_PART".to_string(),
                severity: LintSeverity::Error,
                para_idx: None,
                message: format!(
                    "{part_name} declares <w:endnotePr> but word/endnotes.xml is missing from the package (Word for Windows refuses to open)"
                ),
                snippet: "<w:endnotePr>".to_string(),
            });
        }
    };

    push_note_pr("word/document.xml", doc_has_fn_pr, doc_has_en_pr);
    if let Some(sxml) = settings_xml {
        let (has_fn_pr, has_en_pr) = scan_note_pr_presence(sxml);
        push_note_pr("word/settings.xml", has_fn_pr, has_en_pr);
    }

    if let (Some(cxml), Some(nxml)) = (custom_xml, numbering_xml) {
        if has_mark_as_final_true(cxml) {
            let pic_bullets = count_num_pic_bullets(nxml);
            if pic_bullets >= 2 {
                issues.push(LintIssue {
                    code: "WIN_MARK_FINAL_PIC_BULLET".to_string(),
                    severity: LintSeverity::Error,
                    para_idx: None,
                    message: format!(
                        "docProps/custom.xml sets _MarkAsFinal=true alongside {pic_bullets} <w:numPicBullet> elements in word/numbering.xml (Word for Windows refuses to open)"
                    ),
                    snippet: format!("_MarkAsFinal=true, numPicBullet={pic_bullets}"),
                });
            }
        }
    }

    if let Some(hits) = doc_nested_sdts {
        for (para_idx, snippet) in hits {
            issues.push(LintIssue {
                code: "WIN_NESTED_SDT".to_string(),
                severity: LintSeverity::Error,
                para_idx: *para_idx,
                message: "word/document.xml: nested <w:sdt> inside <w:sdtContent> (Word for Windows refuses to open)".to_string(),
                snippet: snippet.clone(),
            });
        }
    }

    for &(part_name, xml) in extra_story_parts {
        for (para_idx, snippet) in find_nested_sdts_in_xml(xml) {
            issues.push(LintIssue {
                code: "WIN_NESTED_SDT".to_string(),
                severity: LintSeverity::Error,
                para_idx,
                message: format!(
                    "{part_name}: nested <w:sdt> inside <w:sdtContent> (Word for Windows refuses to open)"
                ),
                snippet,
            });
        }
    }

    issues
}

/// Inspects package-level parts (`docProps/core.xml`, `docProps/app.xml`, `word/comments.xml`,
/// `word/commentsExtended.xml`) for pre-submission privacy and review leak hazards (`SUB003`, `SUB004`).
pub fn lint_submission_package_parts(
    doc_xml: &str,
    index: &DocumentIndex,
    core_xml: Option<&str>,
    app_xml: Option<&str>,
    comments_xml: Option<&str>,
    comments_ext_xml: Option<&str>,
) -> Vec<LintIssue> {
    let mut issues = Vec::new();

    // SUB003: Check word/comments.xml when document.xml didn't already surface comment anchors.
    if let Some(cxml) = comments_xml {
        if index.comment_refs.is_empty() && !index.paragraphs.iter().any(|p| p.has_comments) {
            if let Ok(items) = crate::comments::parse_comments_full(cxml, doc_xml, comments_ext_xml)
            {
                if !items.is_empty() {
                    let unresolved = items.iter().filter(|c| !c.resolved).count();
                    issues.push(LintIssue {
                        code: "SUB003".to_string(),
                        severity: LintSeverity::Error,
                        para_idx: items.iter().find_map(|c| c.para_idx),
                        message: format!(
                            "word/comments.xml contains {} comment(s) ({} unresolved); strip comments before submission",
                            items.len(),
                            unresolved
                        ),
                        snippet: items
                            .first()
                            .map(|c| format!("{}: {}", c.author, c.text).chars().take(100).collect())
                            .unwrap_or_default(),
                    });
                }
            }
        }
    }

    // SUB004: Author / Company / LastModifiedBy PII metadata in core.xml / app.xml.
    if let Ok(meta) = crate::sanitize::inspect_metadata(core_xml, app_xml) {
        let pii_fields: Vec<String> = [
            ("creator", &meta.creator),
            ("lastModifiedBy", &meta.last_modified_by),
            ("Company", &meta.company),
            ("Manager", &meta.manager),
            ("keywords", &meta.keywords),
            ("HyperlinkBase", &meta.hyperlink_base),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.as_ref().map(|val| format!("{k}={val}")))
        .collect();

        if !pii_fields.is_empty() {
            issues.push(LintIssue {
                code: "SUB004".to_string(),
                severity: LintSeverity::Error,
                para_idx: None,
                message: format!(
                    "identifying metadata (PII) present in docProps ({}); run `wordx sanitize` before submission",
                    pii_fields.join(", ")
                ),
                snippet: pii_fields.join("; ").chars().take(100).collect(),
            });
        }
    }

    issues
}

/// Detects known UTF-8-as-GBK garbled CJK font names (mojibake) and returns the
/// canonical Chinese font name replacement when matched.
pub fn detect_mojibake_font(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    match trimmed {
        "瀹嬩綋" => Some("宋体"),
        "榛戜綋" => Some("黑体"),
        "妤蜂綋" => Some("楷体"),
        "浠垮畫" => Some("仿宋"),
        "寰蒋闆呴粦" => Some("微软雅黑"),
        "鍗庢枃涓畫" => Some("华文中宋"),
        "鍗庢枃瀹嬩綋" => Some("华文宋体"),
        "鍗庢枃妤蜂綋" => Some("华文楷体"),
        "鍗庢枃浠垮畫" => Some("华文仿宋"),
        "绛夌嚎" => Some("等线"),
        "闅朵功" => Some("隶书"),
        "骞煎渾" => Some("幼圆"),
        _ if trimmed.starts_with("鏂板畫浣") => Some("新宋体"),
        _ => None,
    }
}

#[derive(Clone)]
struct MojibakeAccum {
    suggested: &'static str,
    occurrences: usize,
    first_para_idx: Option<usize>,
    first_snippet: String,
}

fn finalize_mojibake_issues_ref(
    part_name: &str,
    acc: &BTreeMap<String, MojibakeAccum>,
) -> Vec<LintIssue> {
    acc.iter()
        .map(|(garbled, data)| LintIssue {
            code: "FONT_MOJIBAKE".to_string(),
            severity: LintSeverity::Warning,
            para_idx: data.first_para_idx,
            message: format!(
                "{part_name}: mojibake font '{garbled}' ({} occurrence(s)) likely garbled from '{}'; fix with `wordx format text <file> --replace-font \"{garbled}={}\"`",
                data.occurrences, data.suggested, data.suggested
            ),
            snippet: data.first_snippet.clone(),
        })
        .collect()
}

fn finalize_mojibake_issues(
    part_name: &str,
    acc: BTreeMap<String, MojibakeAccum>,
) -> Vec<LintIssue> {
    finalize_mojibake_issues_ref(part_name, &acc)
}

/// Scans `w:rFonts` (`w:ascii`, `w:hAnsi`, `w:eastAsia`, `w:cs`) attributes in an OOXML
/// part and emits one `FONT_MOJIBAKE` warning per distinct garbled font with occurrence
/// count and suggested replacement.
pub fn lint_mojibake_rfonts_in_xml(part_name: &str, xml: &str, is_doc: bool) -> Vec<LintIssue> {
    if is_doc {
        record_doc_xml_scan();
    } else {
        record_styles_xml_scan();
    }
    if !xml.contains("rFonts") {
        return Vec::new();
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut pr_change_depth = 0usize;
    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut acc: BTreeMap<String, MojibakeAccum> = BTreeMap::new();

    let mut record_rfonts = |e: &quick_xml::events::BytesStart<'_>, para_idx: Option<usize>| {
        for attr in e.attributes().flatten() {
            let slot_key = match attr.key.as_ref() {
                "w:ascii" => "w:ascii",
                "w:hAnsi" => "w:hAnsi",
                "w:eastAsia" => "w:eastAsia",
                "w:cs" => "w:cs",
                _ => continue,
            };
            let decoded = wordx_span::decode_attr_value(&attr)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            let trimmed = decoded.trim();
            if let Some(suggested) = detect_mojibake_font(trimmed) {
                let entry = acc
                    .entry(trimmed.to_string())
                    .or_insert_with(|| MojibakeAccum {
                        suggested,
                        occurrences: 0,
                        first_para_idx: para_idx,
                        first_snippet: format!(r#"{slot_key}="{trimmed}""#),
                    });
                entry.occurrences += 1;
            }
        }
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:pPrChange" | "w:rPrChange" => pr_change_depth += 1,
                    "w:p" if is_doc => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    "w:rFonts" if pr_change_depth == 0 => {
                        record_rfonts(
                            e,
                            if is_doc {
                                p_stack.last().copied()
                            } else {
                                None
                            },
                        );
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || pr_change_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" if is_doc => {
                        next_para_idx += 1;
                    }
                    "w:rFonts" => {
                        record_rfonts(
                            e,
                            if is_doc {
                                p_stack.last().copied()
                            } else {
                                None
                            },
                        );
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 {
                    if matches!(qn.as_ref(), "w:pPrChange" | "w:rPrChange") {
                        pr_change_depth = pr_change_depth.saturating_sub(1);
                    } else if is_doc && qn.as_ref() == "w:p" {
                        p_stack.pop();
                    }
                }
            }
            _ => {}
        }
    }

    finalize_mojibake_issues(part_name, acc)
}

/// Scans `<w:font w:name="..."/>` declarations in `word/fontTable.xml` and emits one
/// `FONT_MOJIBAKE` warning per distinct garbled font with occurrence count and suggested fix.
pub fn lint_mojibake_font_table_xml(part_name: &str, ft_xml: &str) -> Vec<LintIssue> {
    if !ft_xml.contains("font") {
        return Vec::new();
    }
    let mut reader = Reader::from_str(ft_xml);
    reader.config_mut().trim_text(false);
    let mut acc: BTreeMap<String, MojibakeAccum> = BTreeMap::new();

    loop {
        let e = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => e,
            _ => continue,
        };
        let qn = e.name();
        let ln = qn
            .as_ref()
            .rsplit_once(':')
            .map_or(qn.as_ref(), |(_, tail)| tail);
        if ln != "font" {
            continue;
        }
        for attr in e.attributes().flatten() {
            let ak = attr.key.as_ref();
            let aln = ak.rsplit_once(':').map_or(ak, |(_, tail)| tail);
            if aln != "name" {
                continue;
            }
            let decoded = wordx_span::decode_attr_value(&attr)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            let trimmed = decoded.trim();
            if let Some(suggested) = detect_mojibake_font(trimmed) {
                let entry = acc
                    .entry(trimmed.to_string())
                    .or_insert_with(|| MojibakeAccum {
                        suggested,
                        occurrences: 0,
                        first_para_idx: None,
                        first_snippet: format!(r#"w:font w:name="{trimmed}""#),
                    });
                entry.occurrences += 1;
            }
        }
    }

    finalize_mojibake_issues(part_name, acc)
}

fn lint_font_table_from_report(
    rep: &crate::format::FontTableAuditReport,
    font_table_xml: Option<&str>,
    profile: LintProfile,
) -> Vec<LintIssue> {
    let mut issues = Vec::new();
    for entry in &rep.declared_fonts {
        for emb in &entry.embeds {
            if emb.path_escape || !emb.present_in_package {
                let target_desc = emb.target.as_deref().unwrap_or("(unresolved r:id)");
                issues.push(LintIssue {
                    code: "FONT001".to_string(),
                    severity: LintSeverity::Error,
                    para_idx: None,
                    message: format!(
                        "word/fontTable.xml declares embedded font '{}' ({}) via r:id='{}' whose target '{}' is missing from the archive or escapes word/",
                        entry.name, emb.variant, emb.rel_id, target_desc
                    ),
                    snippet: format!(r#"w:font w:name="{}" r:id="{}""#, entry.name, emb.rel_id),
                });
            }
        }
    }

    if profile == LintProfile::Submission {
        for font in &rep.unembedded_non_standard_fonts {
            issues.push(LintIssue {
                code: "FONT002".to_string(),
                severity: LintSeverity::Warning,
                para_idx: None,
                message: format!(
                    "non-standard font '{font}' is used in document/styles without embedded payload in word/fontTable.xml"
                ),
                snippet: font.clone(),
            });
        }
    }

    if let Some(ft_xml) = font_table_xml {
        issues.extend(lint_mojibake_font_table_xml("word/fontTable.xml", ft_xml));
    }

    issues
}

/// Checks `word/fontTable.xml` embedded font integrity (`FONT001`) and UTF-8-as-GBK
/// mojibake font declarations (`FONT_MOJIBAKE`) across all profiles, plus unembedded
/// non-standard font usage (`FONT002`) under `LintProfile::Submission`.
pub fn lint_font_table_parts(
    font_table_xml: Option<&str>,
    font_table_rels_xml: Option<&str>,
    doc_xml: &str,
    styles_xml: Option<&str>,
    package_parts: &[String],
    profile: LintProfile,
) -> Vec<LintIssue> {
    let Ok(rep) = crate::format::audit_font_table(
        font_table_xml,
        font_table_rels_xml,
        doc_xml,
        styles_xml,
        package_parts,
    ) else {
        return Vec::new();
    };
    lint_font_table_from_report(&rep, font_table_xml, profile)
}

/// Same as [`lint_font_table_parts`], reusing pre-scanned `w:rFonts` sets from
/// [`LintXmlScan`] and [`StylesLintCache`] without re-parsing `word/document.xml`
/// or `word/styles.xml`.
pub fn lint_font_table_parts_with_scan(
    font_table_xml: Option<&str>,
    font_table_rels_xml: Option<&str>,
    styles: &StylesLintCache,
    scan: &LintXmlScan,
    package_parts: &[String],
    profile: LintProfile,
) -> Vec<LintIssue> {
    let Ok(rep) = crate::format::audit_font_table_with_used_rfonts(
        font_table_xml,
        font_table_rels_xml,
        &scan.doc_used_rfonts,
        &styles.used_rfonts,
        package_parts,
    ) else {
        return Vec::new();
    };
    lint_font_table_from_report(&rep, font_table_xml, profile)
}

#[derive(Default)]
struct StylePaginationNode {
    name: Option<String>,
    based_on: Option<String>,
    outline_lvl: Option<u8>,
    keep_next: Option<bool>,
    widow_control: Option<bool>,
}

#[derive(Default)]
struct StylesPaginationInfo {
    default_keep_next: Option<bool>,
    default_widow_control: Option<bool>,
    styles: BTreeMap<String, StylePaginationNode>,
}

#[derive(Clone, Default)]
struct InlineParaPagination {
    outline_lvl: Option<u8>,
    keep_next: Option<bool>,
    widow_control: Option<bool>,
}

fn parse_w_on_off(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == "w:val" {
            let v = a.value.trim().to_ascii_lowercase();
            return !matches!(v.as_str(), "0" | "false" | "off");
        }
    }
    true
}

#[cfg(test)]
fn parse_styles_pagination_info(styles_xml: &str) -> StylesPaginationInfo {
    record_styles_xml_scan();
    let mut info = StylesPaginationInfo::default();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut in_doc_defaults = false;
    let mut in_ppr_default = false;
    let mut in_default_ppr = false;
    let mut cur_style_id: Option<String> = None;
    let mut cur_node = StylePaginationNode::default();
    let mut in_style_ppr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:pPrChange" {
                    ppr_change_depth += 1;
                    continue;
                }
                if ppr_change_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:docDefaults" => in_doc_defaults = true,
                    "w:pPrDefault" if in_doc_defaults => in_ppr_default = true,
                    "w:pPr" if in_ppr_default => in_default_ppr = true,
                    "w:style" => {
                        let is_para =
                            read_xml_attr(e, "w:type").is_none_or(|t| t.trim() == "paragraph");
                        let sid = read_xml_attr(e, "w:styleId");
                        cur_style_id = if is_para { sid } else { None };
                        cur_node = StylePaginationNode::default();
                        in_style_ppr = false;
                    }
                    "w:name" if cur_style_id.is_some() && !in_style_ppr => {
                        if let Some(v) = read_xml_attr(e, "w:val") {
                            cur_node.name = Some(v);
                        }
                    }
                    "w:basedOn" if cur_style_id.is_some() && !in_style_ppr => {
                        if let Some(v) = read_xml_attr(e, "w:val") {
                            cur_node.based_on = Some(v);
                        }
                    }
                    "w:pPr" if cur_style_id.is_some() => in_style_ppr = true,
                    "w:outlineLvl" if in_style_ppr => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            cur_node.outline_lvl = Some(v);
                        }
                    }
                    "w:keepNext" if in_default_ppr => {
                        info.default_keep_next = Some(parse_w_on_off(e));
                    }
                    "w:widowControl" if in_default_ppr => {
                        info.default_widow_control = Some(parse_w_on_off(e));
                    }
                    "w:keepNext" if in_style_ppr => {
                        cur_node.keep_next = Some(parse_w_on_off(e));
                    }
                    "w:widowControl" if in_style_ppr => {
                        cur_node.widow_control = Some(parse_w_on_off(e));
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || ppr_change_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:style" => {
                        let is_para =
                            read_xml_attr(e, "w:type").is_none_or(|t| t.trim() == "paragraph");
                        if is_para && let Some(id) = read_xml_attr(e, "w:styleId") {
                            info.styles.insert(id, StylePaginationNode::default());
                        }
                    }
                    "w:name" if cur_style_id.is_some() && !in_style_ppr => {
                        if let Some(v) = read_xml_attr(e, "w:val") {
                            cur_node.name = Some(v);
                        }
                    }
                    "w:basedOn" if cur_style_id.is_some() && !in_style_ppr => {
                        if let Some(v) = read_xml_attr(e, "w:val") {
                            cur_node.based_on = Some(v);
                        }
                    }
                    "w:outlineLvl" if in_style_ppr => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            cur_node.outline_lvl = Some(v);
                        }
                    }
                    "w:keepNext" if in_default_ppr => {
                        info.default_keep_next = Some(parse_w_on_off(e));
                    }
                    "w:widowControl" if in_default_ppr => {
                        info.default_widow_control = Some(parse_w_on_off(e));
                    }
                    "w:keepNext" if in_style_ppr => {
                        cur_node.keep_next = Some(parse_w_on_off(e));
                    }
                    "w:widowControl" if in_style_ppr => {
                        cur_node.widow_control = Some(parse_w_on_off(e));
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:pPrChange" {
                    ppr_change_depth = ppr_change_depth.saturating_sub(1);
                    continue;
                }
                if ppr_change_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:pPr" if in_default_ppr => in_default_ppr = false,
                    "w:pPrDefault" => in_ppr_default = false,
                    "w:docDefaults" => in_doc_defaults = false,
                    "w:pPr" if in_style_ppr => in_style_ppr = false,
                    "w:style" => {
                        if let Some(id) = cur_style_id.take() {
                            info.styles.insert(id, std::mem::take(&mut cur_node));
                        }
                        in_style_ppr = false;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    info
}

#[cfg(test)]
fn scan_inline_para_pagination(para_xml: &str) -> InlineParaPagination {
    record_inline_para_ppr_scan();
    let mut inline = InlineParaPagination::default();
    if !para_xml.contains("<w:pPr") {
        return inline;
    }
    let mut reader = Reader::from_str(para_xml);
    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => p_depth += 1,
                    "w:pPr" if p_depth == 1 && ppr_change_depth == 0 => ppr_depth += 1,
                    "w:pPrChange" if p_depth == 1 && ppr_depth == 1 => ppr_change_depth += 1,
                    "w:keepNext" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        inline.keep_next = Some(parse_w_on_off(e));
                    }
                    "w:widowControl" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        inline.widow_control = Some(parse_w_on_off(e));
                    }
                    "w:outlineLvl" if p_depth == 1 && ppr_depth == 1 && ppr_change_depth == 0 => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            inline.outline_lvl = Some(v);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && p_depth == 1
                    && ppr_depth == 1
                    && ppr_change_depth == 0 =>
            {
                match e.name().as_ref() {
                    "w:keepNext" => inline.keep_next = Some(parse_w_on_off(e)),
                    "w:widowControl" => inline.widow_control = Some(parse_w_on_off(e)),
                    "w:outlineLvl" => {
                        if let Some(v) =
                            read_xml_attr(e, "w:val").and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            inline.outline_lvl = Some(v);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:pPrChange" if p_depth == 1 && ppr_depth == 1 => {
                        ppr_change_depth = ppr_change_depth.saturating_sub(1);
                    }
                    "w:pPr" if p_depth == 1 && ppr_change_depth == 0 => {
                        ppr_depth = ppr_depth.saturating_sub(1);
                        if ppr_depth == 0 {
                            break;
                        }
                    }
                    "w:p" => {
                        p_depth = p_depth.saturating_sub(1);
                        if p_depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    inline
}

impl StylesPaginationInfo {
    fn resolve_heading_level(
        &self,
        style_id: Option<&str>,
        inline: &InlineParaPagination,
    ) -> Option<u8> {
        if let Some(lvl) = inline.outline_lvl {
            return (lvl <= 8).then_some(lvl + 1);
        }
        if let Some(mut cur) = style_id {
            let mut visited: BTreeSet<&str> = BTreeSet::new();
            for _ in 0..32 {
                if !visited.insert(cur) {
                    break;
                }
                if let Some(node) = self.styles.get(cur) {
                    if let Some(lvl) = node.outline_lvl {
                        return (lvl <= 8).then_some(lvl + 1);
                    }
                    if let Some(lvl) =
                        crate::stats::infer_heading_level_from_name(cur).or_else(|| {
                            node.name
                                .as_deref()
                                .and_then(crate::stats::infer_heading_level_from_name)
                        })
                    {
                        return Some(lvl);
                    }
                    match node.based_on.as_deref() {
                        Some(parent) => cur = parent,
                        None => break,
                    }
                } else {
                    return crate::stats::infer_heading_level_from_name(cur);
                }
            }
        }
        None
    }

    fn resolve_para_pagination(
        &self,
        style_id: Option<&str>,
        inline: &InlineParaPagination,
    ) -> (bool, bool, bool) {
        let mut chain_outline_lvl: Option<u8> = None;
        let mut chain_heading_name = false;
        let mut chain_keep_next: Option<bool> = None;
        let mut chain_widow_control: Option<bool> = None;

        if let Some(mut cur) = style_id {
            let mut visited: BTreeSet<&str> = BTreeSet::new();
            for _ in 0..32 {
                if !visited.insert(cur) {
                    break;
                }
                if crate::stats::infer_heading_level_from_name(cur).is_some() {
                    chain_heading_name = true;
                }
                let Some(node) = self.styles.get(cur) else {
                    break;
                };
                if node
                    .name
                    .as_deref()
                    .and_then(crate::stats::infer_heading_level_from_name)
                    .is_some()
                {
                    chain_heading_name = true;
                }
                if chain_outline_lvl.is_none() {
                    chain_outline_lvl = node.outline_lvl;
                }
                if chain_keep_next.is_none() {
                    chain_keep_next = node.keep_next;
                }
                if chain_widow_control.is_none() {
                    chain_widow_control = node.widow_control;
                }
                match node.based_on.as_deref() {
                    Some(parent) => cur = parent,
                    None => break,
                }
            }
        }

        let is_heading = if let Some(lvl) = inline.outline_lvl {
            lvl <= 8
        } else if let Some(lvl) = chain_outline_lvl {
            lvl <= 8
        } else {
            chain_heading_name
        };

        let effective_keep_next = inline
            .keep_next
            .or(chain_keep_next)
            .or(self.default_keep_next)
            .unwrap_or(false);
        let effective_widow_control = inline
            .widow_control
            .or(chain_widow_control)
            .or(self.default_widow_control)
            .unwrap_or(true);

        (is_heading, effective_keep_next, effective_widow_control)
    }
}

fn check_pagination_rules_with_scan(
    index: &DocumentIndex,
    styles_info: &StylesPaginationInfo,
    inline_pagination: &[InlineParaPagination],
    issues: &mut Vec<LintIssue>,
) {
    let default_inline = InlineParaPagination::default();
    for p in &index.paragraphs {
        let inline = inline_pagination.get(p.index).unwrap_or(&default_inline);
        let (is_heading, effective_keep_next, effective_widow_control) =
            styles_info.resolve_para_pagination(p.style.as_deref(), inline);
        let text = p.final_text.trim();

        if !text.is_empty() && is_heading && !effective_keep_next {
            issues.push(LintIssue {
                code: "PAG001".to_string(),
                severity: LintSeverity::Warning,
                para_idx: Some(p.index),
                message: "heading paragraph missing <w:keepNext/> (may orphan at page bottom); run `wordx format para --keep-next true`".to_string(),
                snippet: text.chars().take(100).collect(),
            });
        }

        if !effective_widow_control && (!text.is_empty() || inline.widow_control == Some(false)) {
            issues.push(LintIssue {
                code: "PAG002".to_string(),
                severity: LintSeverity::Warning,
                para_idx: Some(p.index),
                message: "widow/orphan control disabled (<w:widowControl w:val=\"0\"/>); run `wordx format para --widow-control true`".to_string(),
                snippet: if text.is_empty() {
                    "<w:widowControl w:val=\"0\"/>".to_string()
                } else {
                    text.chars().take(100).collect()
                },
            });
        }
    }
}

struct DeclaredAcronym {
    acr: String,
    phrase: String,
    words_lower: Vec<String>,
    para_idx: usize,
}

fn check_academic_nomenclature_rules_with_scan(
    xml: &str,
    index: &DocumentIndex,
    styles_info: &StylesPaginationInfo,
    inline_pagination: &[InlineParaPagination],
    issues: &mut Vec<LintIssue>,
) {
    let bib_field_paras = collect_bibliography_field_para_indices(index);
    let default_inline = InlineParaPagination::default();

    let mut declared_acronyms: Vec<DeclaredAcronym> = Vec::new();
    let mut seen_acrs: BTreeSet<String> = BTreeSet::new();
    let mut acr_by_first_word: HashMap<String, Vec<usize>> = HashMap::new();
    let mut declared_symbols: HashMap<(String, String), usize> = HashMap::new();
    let mut in_references_section = false;
    let mut references_heading_level: Option<u8> = None;

    for p in &index.paragraphs {
        let p_xml = p.span.slice(xml);
        let text_cow: Cow<'_, str> = if p.has_math {
            Cow::Owned(extract_para_text_with_math(p_xml))
        } else {
            Cow::Borrowed(p.final_text.as_str())
        };
        let text = text_cow.trim();
        if text.is_empty() {
            continue;
        }

        let inline = inline_pagination.get(p.index).unwrap_or(&default_inline);
        let heading_level = styles_info.resolve_heading_level(p.style.as_deref(), inline);
        let is_heading_style =
            heading_level.is_some() || has_heading_style_name(p.style.as_deref(), styles_info);

        if !p.in_table && !p.in_textbox {
            if is_references_heading_para(text, is_heading_style) {
                in_references_section = true;
                references_heading_level = heading_level;
                continue;
            }
            if in_references_section
                && is_non_reference_section_reset_para(
                    text,
                    is_heading_style,
                    heading_level,
                    references_heading_level,
                )
            {
                in_references_section = false;
                references_heading_level = None;
                continue;
            }
        }

        if in_references_section
            || bib_field_paras.contains(&p.index)
            || is_reference_or_bibliography_style_para(p, styles_info)
            || is_standalone_reference_entry(text, p_xml)
        {
            continue;
        }

        // ACR002: bureaucratic parenthetical plurals `(s)` / `(es)` in prose (math excluded via final_text).
        let raw_prose = p.final_text.trim();
        if !raw_prose.is_empty()
            && let Some(re_bup) = bureaucratic_plural_regex()
        {
            for cap in re_bup.captures_iter(raw_prose) {
                let Some(full) = cap.get(0) else {
                    continue;
                };
                let Some(stem) = cap.get(1) else {
                    continue;
                };
                if is_math_fn_stem(stem.as_str()) {
                    continue;
                }
                issues.push(LintIssue {
                    code: "ACR002".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message: format!(
                        "bureaucratic parenthetical plural '{}'; avoid '(s)'/'(es)' in academic prose and choose singular or plural",
                        full.as_str()
                    ),
                    snippet: raw_prose.chars().take(100).collect(),
                });
            }
        }

        if is_heading_or_caption_para(p, inline, text, styles_info) || is_keywords_para(text) {
            continue;
        }

        // ACR001: check bounce-backs against acronyms declared in strictly earlier paragraphs.
        if !declared_acronyms.is_empty() {
            let tokens = tokenize_alpha_words(text);
            let mut flagged_acr_in_para: BTreeSet<usize> = BTreeSet::new();
            for idx in 0..tokens.len() {
                let Some(candidates) = acr_by_first_word.get(tokens[idx].as_str()) else {
                    continue;
                };
                for &decl_idx in candidates {
                    if flagged_acr_in_para.contains(&decl_idx) {
                        continue;
                    }
                    let decl = &declared_acronyms[decl_idx];
                    let n = decl.words_lower.len();
                    if idx + n > tokens.len() {
                        continue;
                    }
                    let non_final_ok = (0..n - 1).all(|k| tokens[idx + k] == decl.words_lower[k]);
                    if non_final_ok
                        && word_matches_singular_or_plural(
                            &tokens[idx + n - 1],
                            &decl.words_lower[n - 1],
                        )
                    {
                        flagged_acr_in_para.insert(decl_idx);
                        issues.push(LintIssue {
                            code: "ACR001".to_string(),
                            severity: LintSeverity::Warning,
                            para_idx: Some(p.index),
                            message: format!(
                                "acronym bounce-back: '{}' repeats declared phrase '{}' after '{}' was introduced in paragraph {}; use '{}'",
                                tokens[idx..idx + n].join(" "),
                                decl.phrase,
                                decl.acr,
                                decl.para_idx + 1,
                                decl.acr
                            ),
                            snippet: text.chars().take(100).collect(),
                        });
                    }
                }
            }
        }

        // Record new acronym declarations in this body paragraph.
        if let Some(re_acr) = paren_acronym_regex() {
            for cap in re_acr.captures_iter(text) {
                let Some(full_m) = cap.get(0) else {
                    continue;
                };
                let Some(acr_m) = cap.get(1) else {
                    continue;
                };
                let acr = acr_m.as_str();
                if is_roman_numeral(acr) || seen_acrs.contains(acr) {
                    continue;
                }
                let before = &text[..full_m.start()];
                if let Some((phrase, words_lower)) = extract_acronym_full_phrase(before, acr) {
                    let decl_idx = declared_acronyms.len();
                    if let Some(first_word) = words_lower.first().cloned() {
                        acr_by_first_word
                            .entry(first_word)
                            .or_default()
                            .push(decl_idx);
                        seen_acrs.insert(acr.to_string());
                        declared_acronyms.push(DeclaredAcronym {
                            acr: acr.to_string(),
                            phrase,
                            words_lower,
                            para_idx: p.index,
                        });
                    }
                }
            }
        }

        // SYM001: detect duplicate parenthetical symbol re-definitions `<term> (<symbol>)`.
        let mut flagged_sym_in_para: BTreeSet<(String, String)> = BTreeSet::new();
        if let Some(re_sym) = paren_symbol_regex() {
            for cap in re_sym.captures_iter(text) {
                let Some(full_m) = cap.get(0) else {
                    continue;
                };
                let Some(sym_m) = cap.get(1) else {
                    continue;
                };
                let before = &text[..full_m.start()];
                if !before.ends_with(char::is_whitespace) {
                    continue;
                }
                let sym = sym_m.as_str().trim();
                if !is_math_or_physics_symbol(sym) {
                    continue;
                }
                let Some((term_display, term_key)) = extract_preceding_symbol_term(before) else {
                    continue;
                };
                let key = (term_key, sym.to_string());
                if let Some(&prev_para) = declared_symbols.get(&key) {
                    if p.index > prev_para && flagged_sym_in_para.insert(key) {
                        issues.push(LintIssue {
                            code: "SYM001".to_string(),
                            severity: LintSeverity::Warning,
                            para_idx: Some(p.index),
                            message: format!(
                                "duplicate parenthetical symbol definition '{} ({})' (already introduced in paragraph {}); refer directly to '{} {}' without parentheses",
                                term_display,
                                sym,
                                prev_para + 1,
                                term_display,
                                sym
                            ),
                            snippet: text.chars().take(100).collect(),
                        });
                    }
                } else {
                    declared_symbols.insert(key, p.index);
                }
            }
        }
    }
}

fn extract_para_text_with_math(para_xml: &str) -> String {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut out = String::new();
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut rpr_depth = 0usize;
    let mut instr_depth = 0usize;
    let mut in_text_elem = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:del" => del_depth += 1,
                "w:pPr" => ppr_depth += 1,
                "w:rPr" | "m:rPr" => rpr_depth += 1,
                "w:instrText" | "w:delInstrText" => instr_depth += 1,
                "w:t" | "m:t"
                    if fallback_depth == 0
                        && del_depth == 0
                        && ppr_depth == 0
                        && rpr_depth == 0
                        && instr_depth == 0 =>
                {
                    in_text_elem = true;
                }
                _ => {}
            },
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && del_depth == 0
                    && ppr_depth == 0
                    && rpr_depth == 0
                    && instr_depth == 0 =>
            {
                if matches!(e.name().as_ref(), "w:tab" | "w:br" | "w:cr") {
                    out.push(' ');
                }
            }
            Ok(Event::Text(ref e)) if in_text_elem => {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(ref e)) if in_text_elem => {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    out.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:del" => del_depth = del_depth.saturating_sub(1),
                "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                "w:rPr" | "m:rPr" => rpr_depth = rpr_depth.saturating_sub(1),
                "w:instrText" | "w:delInstrText" => instr_depth = instr_depth.saturating_sub(1),
                "w:t" | "m:t" => in_text_elem = false,
                _ => {}
            },
            _ => {}
        }
    }

    out
}

fn is_keywords_para(trimmed: &str) -> bool {
    let t = trimmed.trim();
    if ["关键词", "关键字", "關鍵詞", "關鍵字"].iter().any(|p| {
        t.strip_prefix(p)
            .is_some_and(|rest| rest.trim_start().starts_with([':', '：']))
    }) {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    ["keywords", "key words", "keyword", "index terms"]
        .iter()
        .any(|p| {
            lower
                .strip_prefix(p)
                .is_some_and(|rest| rest.trim_start().starts_with([':', '：']))
        })
}

fn is_heading_or_caption_para(
    p: &wordx_span::ParagraphSpan,
    inline: &InlineParaPagination,
    trimmed_text: &str,
    styles_info: &StylesPaginationInfo,
) -> bool {
    let (is_heading_pag, _, _) = styles_info.resolve_para_pagination(p.style.as_deref(), inline);
    if is_heading_pag {
        return true;
    }

    if let Some(mut cur) = p.style.as_deref() {
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        for _ in 0..32 {
            if !visited.insert(cur) {
                break;
            }
            if is_heading_or_caption_style_name(cur) {
                return true;
            }
            let Some(node) = styles_info.styles.get(cur) else {
                break;
            };
            if node
                .name
                .as_deref()
                .is_some_and(is_heading_or_caption_style_name)
            {
                return true;
            }
            match node.based_on.as_deref() {
                Some(parent) => cur = parent,
                None => break,
            }
        }
    }

    is_standalone_caption_text(trimmed_text) || is_standalone_section_header(trimmed_text)
}

fn is_heading_style_name_only(raw: &str) -> bool {
    if crate::stats::infer_heading_level_from_name(raw).is_some() {
        return true;
    }
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("heading")
        || lower == "title"
        || lower == "subtitle"
        || lower.starts_with("title ")
        || lower.starts_with("标题")
}

fn has_heading_style_name(style_id: Option<&str>, styles_info: &StylesPaginationInfo) -> bool {
    let Some(mut cur) = style_id else {
        return false;
    };
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    for _ in 0..32 {
        if !visited.insert(cur) {
            break;
        }
        if is_heading_style_name_only(cur) {
            return true;
        }
        let Some(node) = styles_info.styles.get(cur) else {
            break;
        };
        if node.name.as_deref().is_some_and(is_heading_style_name_only) {
            return true;
        }
        match node.based_on.as_deref() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    false
}

fn is_heading_or_caption_style_name(raw: &str) -> bool {
    if is_heading_style_name_only(raw) {
        return true;
    }
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("caption")
        || lower == "abstract"
        || lower.contains("图题")
        || lower.contains("表题")
}

pub(crate) fn is_bibliography_field_instr(instr: &str) -> bool {
    let trimmed = instr.trim();
    matches!(
        wordx_cite::classify_instr(trimmed),
        wordx_cite::CitationKind::ZoteroBibl
            | wordx_cite::CitationKind::EndNoteReflist
            | wordx_cite::CitationKind::NoteExpressBib
    ) || trimmed.contains("ZOTERO_BIBL")
        || trimmed.contains("EN.REFLIST")
        || trimmed.contains("NE.Bib")
        || trimmed.contains("NoteExpressBib")
        || trimmed == "BIBLIOGRAPHY"
        || trimmed.starts_with("BIBLIOGRAPHY ")
}

pub(crate) fn collect_bibliography_field_para_indices(index: &DocumentIndex) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for field in &index.fields {
        if !is_bibliography_field_instr(&field.instr_text) {
            continue;
        }
        match (field.para_idx, field.end_para_idx) {
            (Some(start), Some(end)) if start <= end => {
                for idx in start..=end {
                    out.insert(idx);
                }
            }
            (Some(start), _) => {
                out.insert(start);
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn is_reference_or_bibliography_style_name(raw: &str) -> bool {
    if is_bibliography_style_name(raw) {
        return true;
    }
    let lower = raw.trim().to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '_' && *c != '-')
        .collect();
    matches!(
        compact.as_str(),
        "reference"
            | "references"
            | "referencelist"
            | "referenceitem"
            | "referenceentry"
            | "reflist"
            | "refentry"
            | "bibentry"
            | "bibitem"
            | "bibtext"
            | "workscited"
            | "literaturecited"
            | "endnotebibliography"
            | "mendeleybibliography"
            | "noteexpressbibliography"
    ) || compact.contains("bibliography")
        || raw.contains("参考文献")
}

fn is_reference_or_bibliography_style_para(
    p: &wordx_span::ParagraphSpan,
    styles_info: &StylesPaginationInfo,
) -> bool {
    let Some(mut cur) = p.style.as_deref() else {
        return false;
    };
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    for _ in 0..32 {
        if !visited.insert(cur) {
            break;
        }
        if is_reference_or_bibliography_style_name(cur) {
            return true;
        }
        let Some(node) = styles_info.styles.get(cur) else {
            break;
        };
        if node
            .name
            .as_deref()
            .is_some_and(is_reference_or_bibliography_style_name)
        {
            return true;
        }
        match node.based_on.as_deref() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    false
}

fn normalize_section_heading_title(trimmed: &str, allow_trailing_period: bool) -> String {
    let without_num =
        if let Some(m) = leading_section_number_regex().and_then(|re| re.find(trimmed)) {
            let rest = trimmed[m.end()..].trim();
            if rest.is_empty() { trimmed } else { rest }
        } else {
            trimmed
        };
    let mut s = without_num.trim().trim_end_matches([':', '：']);
    if allow_trailing_period {
        s = s.trim_end_matches(['.', '。']);
    }
    s.trim().to_ascii_lowercase()
}

fn is_references_heading_title(normalized: &str) -> bool {
    matches!(
        normalized,
        "references"
            | "reference"
            | "bibliography"
            | "works cited"
            | "literature cited"
            | "references cited"
            | "reference list"
            | "references and notes"
            | "method references"
            | "methods references"
            | "additional references"
            | "extended data references"
            | "supplementary references"
            | "参考文献"
    )
}

fn is_references_heading_para(trimmed: &str, is_heading_style: bool) -> bool {
    if trimmed.is_empty() || trimmed.split_whitespace().count() > 8 || trimmed.chars().count() > 80
    {
        return false;
    }
    if !is_heading_style
        && (trimmed.contains('(')
            || trimmed.contains('（')
            || trimmed.ends_with(['.', '!', '?', ';', ',', '。', '！', '？', '；', '，']))
    {
        return false;
    }
    let normalized = normalize_section_heading_title(trimmed, is_heading_style);
    is_references_heading_title(&normalized)
}

fn is_known_non_reference_section_title(normalized: &str) -> bool {
    if matches!(
        normalized,
        "abstract"
            | "introduction"
            | "background"
            | "methods"
            | "online methods"
            | "materials and methods"
            | "data"
            | "data and methods"
            | "results"
            | "discussion"
            | "results and discussion"
            | "conclusion"
            | "conclusions"
            | "acknowledgements"
            | "acknowledgments"
            | "data availability"
            | "code availability"
            | "author contributions"
            | "competing interests"
            | "ethics declarations"
            | "additional information"
            | "funding"
            | "extended data"
            | "extended data figures"
            | "extended data tables"
            | "supplementary information"
            | "supplementary material"
            | "supplementary materials"
            | "supporting information"
            | "supplementary methods"
            | "supplementary notes"
            | "supplementary text"
            | "supplementary data"
            | "supplementary figures"
            | "supplementary tables"
            | "figure legends"
            | "figure captions"
            | "table captions"
            | "appendix"
            | "appendices"
            | "摘要"
            | "引言"
            | "方法"
            | "数据与方法"
            | "结果"
            | "讨论"
            | "结果与讨论"
            | "结论"
            | "致谢"
            | "附录"
            | "补充材料"
            | "附件"
    ) {
        return true;
    }
    appendix_or_supp_section_regex().is_some_and(|re| re.is_match(normalized))
}

fn is_non_reference_section_reset_para(
    trimmed: &str,
    is_heading_style: bool,
    heading_level: Option<u8>,
    references_heading_level: Option<u8>,
) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    let normalized = normalize_section_heading_title(trimmed, is_heading_style);
    if is_references_heading_title(&normalized) {
        return false;
    }
    if is_heading_style {
        if is_known_non_reference_section_title(&normalized) {
            return true;
        }
        return match heading_level {
            Some(lvl) => lvl <= references_heading_level.unwrap_or(1),
            None => true,
        };
    }
    if trimmed.split_whitespace().count() > 12
        || trimmed.contains('(')
        || trimmed.contains('（')
        || trimmed.ends_with(['.', '!', '?', ';', ',', '。', '！', '？', '；', '，'])
    {
        return false;
    }
    is_known_non_reference_section_title(&normalized)
}

fn has_ref_pub_signal(rest: &str) -> bool {
    ref_pub_year_regex().is_some_and(|re| re.is_match(rest))
        || ref_strong_bib_marker_regex().is_some_and(|re| re.is_match(rest))
}

fn has_ref_second_author(rest: &str) -> bool {
    let prefix_end = rest
        .char_indices()
        .nth(160)
        .map_or(rest.len(), |(idx, _)| idx);
    let prefix = &rest[..prefix_end];
    ref_amp_author_regex().is_some_and(|re| re.is_match(prefix))
        || any_comma_initial_author_regex().is_some_and(|re| re.find_iter(prefix).count() >= 2)
}

pub(crate) fn is_standalone_reference_entry(trimmed: &str, p_xml: &str) -> bool {
    if let Some(m) = bracketed_ref_prefix_regex().and_then(|re| re.find(trimmed)) {
        let rest = trimmed[m.end()..].trim_start();
        if rest.is_empty() {
            return false;
        }
        return comma_initial_author_regex().is_some_and(|re| re.is_match(rest))
            || vancouver_author_regex().is_some_and(|re| re.is_match(rest))
            || ref_et_al_regex().is_some_and(|re| re.is_match(rest))
            || has_ref_pub_signal(rest);
    }

    if let Some(m) = numbered_ref_prefix_regex().and_then(|re| re.find(trimmed)) {
        let rest = trimmed[m.end()..].trim_start();
        if rest.is_empty() {
            return false;
        }
        if ref_strong_bib_marker_regex().is_some_and(|re| re.is_match(rest)) {
            return true;
        }
        if comma_initial_author_regex().is_some_and(|re| re.is_match(rest)) {
            return has_ref_pub_signal(rest)
                || ref_et_al_regex().is_some_and(|re| re.is_match(rest))
                || has_ref_second_author(rest);
        }
        if vancouver_author_regex().is_some_and(|re| re.is_match(rest)) && has_ref_pub_signal(rest)
        {
            return true;
        }
        return false;
    }

    // Word auto-numbered (<w:numPr>) reference entry without literal `1. ` prefix in text.
    if p_xml.contains("<w:numPr")
        && comma_initial_author_regex().is_some_and(|re| re.is_match(trimmed))
        && has_ref_pub_signal(trimmed)
    {
        return true;
    }

    false
}

pub(crate) fn is_caption_prose_starter(word: &str) -> bool {
    matches!(
        word,
        "shows"
            | "show"
            | "illustrates"
            | "illustrate"
            | "presents"
            | "present"
            | "displays"
            | "display"
            | "demonstrates"
            | "demonstrate"
            | "compares"
            | "compare"
            | "summarizes"
            | "summarize"
            | "summarises"
            | "summarise"
            | "reveals"
            | "reveal"
            | "confirms"
            | "confirm"
            | "indicates"
            | "indicate"
            | "depicts"
            | "depict"
            | "plots"
            | "plot"
            | "maps"
            | "map"
            | "highlights"
            | "highlight"
            | "provides"
            | "provide"
            | "lists"
            | "list"
            | "reports"
            | "report"
            | "suggests"
            | "suggest"
            | "gives"
            | "give"
            | "contains"
            | "contain"
            | "describes"
            | "describe"
            | "examines"
            | "examine"
            | "evaluates"
            | "evaluate"
            | "quantifies"
            | "quantify"
            | "is"
            | "are"
            | "was"
            | "were"
            | "has"
            | "have"
            | "can"
            | "may"
            | "will"
            | "would"
            | "also"
            | "further"
            | "clearly"
            | "directly"
            | "and"
            | "or"
    )
}

pub(crate) fn is_standalone_caption_text(trimmed: &str) -> bool {
    let clean = trimmed
        .trim_start_matches(['\u{FEFF}', '\u{200B}'])
        .trim_start();
    let Some(m) = caption_prefix_regex().and_then(|re| re.find(clean)) else {
        return false;
    };
    let rest = &clean[m.end()..];
    if rest.is_empty() {
        return true;
    }
    let Some(first_ch) = rest.chars().next() else {
        return true;
    };
    if matches!(first_ch, '.' | ':' | '：' | '．' | '|' | '—' | '、') {
        return true;
    }
    if matches!(first_ch, '-' | '–') {
        let after_dash = &rest[first_ch.len_utf8()..];
        return !after_dash.starts_with(|c: char| c.is_ascii_digit());
    }
    if first_ch.is_whitespace() {
        let after_ws = rest.trim_start();
        if after_ws.is_empty() {
            return true;
        }
        if after_ws.starts_with(['.', ':', '：', '．', '|', '-', '–', '—', '、']) {
            return true;
        }
        let first_word_end = after_ws
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after_ws.len());
        let first_word = &after_ws[..first_word_end];
        if !first_word.is_empty() && is_caption_prose_starter(first_word) {
            return false;
        }
        return true;
    }
    false
}

fn is_standalone_section_header(trimmed: &str) -> bool {
    if trimmed.is_empty()
        || trimmed.contains('(')
        || trimmed.contains('（')
        || trimmed.ends_with([
            '.', '!', '?', ';', ',', ':', '。', '！', '？', '；', '，', '：',
        ])
    {
        return false;
    }
    if trimmed.split_whitespace().count() > 10 {
        return false;
    }
    if section_num_prefix_regex().is_some_and(|re| re.is_match(trimmed)) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    is_references_heading_title(&lower) || is_known_non_reference_section_title(&lower)
}

fn list_fragment_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:\(\d+\)|\([A-Za-z]\)|\[\d+\]|\d+\)|[A-Za-z]\)|[•·▪◦●○■□◆◇✓✗\-*]\s+)").ok()
    })
    .as_ref()
}

pub(crate) fn is_list_fragment_text(trimmed: &str) -> bool {
    let clean = trimmed
        .trim_start_matches(['\u{FEFF}', '\u{200B}'])
        .trim_start();
    if clean.is_empty() {
        return false;
    }
    list_fragment_regex().is_some_and(|re| re.is_match(clean))
        || clean
            .chars()
            .next()
            .is_some_and(|c| ('\u{2460}'..='\u{2473}').contains(&c))
}

fn explicit_heading_prefix_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:\d+(?:[.．]\d+)+\.?\s+\S|\d+(?:[.．]\d+)*[.．、]\s*[\p{Lu}\u{4E00}-\u{9FFF}]|(?:I|II|III|IV|V|VI|VII|VIII|IX|X|XI|XII)\.\s+[\p{Lu}\u{4E00}-\u{9FFF}]|第[一二三四五六七八九十百千\d]+[章节部分篇](?:\s*\S|\s+\S)|[一二三四五六七八九十百千]+、\s*\S|[（(][一二三四五六七八九十百千]+[）)]\s*\S|(?i:chapter|section|appendix)\s+(?:\d+(?:\.\d+)*|[A-Z])(?:\s*[:：\-–—]\s*|\s+)\S)",
        )
        .ok()
    })
    .as_ref()
}

pub(crate) fn is_explicit_numbered_heading_text(trimmed: &str) -> bool {
    let clean = trimmed.trim_start_matches(['\u{FEFF}', '\u{200B}']).trim();
    if clean.is_empty()
        || clean.chars().count() > 80
        || clean.split_whitespace().count() > 12
        || clean.contains(['\n', '\r', '\t'])
        || clean.contains("....")
        || clean.contains("···")
        || is_list_fragment_text(clean)
    {
        return false;
    }
    if clean.ends_with(['.', '。', '!', '！', '?', '？', ';', '；', ',', '，']) {
        return false;
    }
    let Some(m) = explicit_heading_prefix_regex().and_then(|re| re.find(clean)) else {
        return false;
    };
    let rest = &clean[m.end()..];
    if rest.contains(". ") || rest.contains('。') || rest.contains("? ") || rest.contains("! ") {
        return false;
    }
    true
}

fn tokenize_alpha_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur_start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            if cur_start.is_none() {
                cur_start = Some(idx);
            }
        } else if let Some(s) = cur_start.take() {
            words.push(text[s..idx].to_lowercase());
        }
    }
    if let Some(s) = cur_start {
        words.push(text[s..].to_lowercase());
    }
    words
}

fn is_phrase_stopword(w: &str) -> bool {
    matches!(
        w,
        "of" | "the"
            | "and"
            | "or"
            | "for"
            | "in"
            | "on"
            | "at"
            | "to"
            | "by"
            | "with"
            | "from"
            | "as"
            | "a"
            | "an"
            | "is"
            | "are"
            | "was"
            | "were"
            | "this"
            | "that"
            | "these"
            | "those"
            | "our"
            | "their"
            | "its"
            | "such"
    )
}

fn is_symbol_term_stopword(w: &str) -> bool {
    is_phrase_stopword(w)
        || matches!(
            w,
            "be" | "being"
                | "been"
                | "which"
                | "where"
                | "when"
                | "while"
                | "whereas"
                | "equals"
                | "denotes"
                | "represents"
                | "denoted"
                | "written"
                | "defined"
                | "here"
                | "then"
                | "thus"
                | "also"
                | "both"
                | "each"
                | "all"
                | "any"
                | "has"
                | "have"
                | "had"
                | "can"
                | "may"
                | "will"
                | "would"
                | "could"
                | "should"
                | "into"
                | "onto"
                | "over"
                | "under"
                | "above"
                | "below"
                | "between"
                | "among"
        )
}

fn is_math_fn_stem(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "cos"
            | "sin"
            | "tan"
            | "sec"
            | "csc"
            | "cot"
            | "exp"
            | "log"
            | "abs"
            | "max"
            | "min"
            | "std"
            | "var"
            | "avg"
            | "sum"
            | "arg"
            | "det"
            | "dim"
            | "mod"
            | "sgn"
            | "sup"
            | "inf"
            | "vec"
            | "mat"
            | "len"
            | "int"
            | "lim"
            | "erf"
            | "deg"
            | "rad"
    )
}

fn is_roman_numeral(acr: &str) -> bool {
    matches!(
        acr,
        "II" | "III" | "IV" | "VI" | "VII" | "VIII" | "IX" | "XI" | "XII" | "XIII" | "XIV" | "XV"
    )
}

fn match_acronym_rec(words: &[&str], w_idx: usize, acr: &[char], a_idx: usize) -> bool {
    if w_idx == words.len() {
        return a_idx == acr.len();
    }
    if a_idx >= acr.len() {
        return false;
    }
    let w = words[w_idx];
    let is_edge = w_idx == 0 || w_idx + 1 == words.len();
    if !is_edge && is_phrase_stopword(w) && match_acronym_rec(words, w_idx + 1, acr, a_idx) {
        return true;
    }
    let mut chars = w.chars();
    if chars.next() != Some(acr[a_idx]) {
        return false;
    }
    if match_acronym_rec(words, w_idx + 1, acr, a_idx + 1) {
        return true;
    }
    let mut cur_a = a_idx + 1;
    for ch in chars {
        if cur_a < acr.len() && ch == acr[cur_a] {
            cur_a += 1;
            if match_acronym_rec(words, w_idx + 1, acr, cur_a) {
                return true;
            }
        }
    }
    false
}

fn extract_acronym_full_phrase(before_paren: &str, acr: &str) -> Option<(String, Vec<String>)> {
    if !before_paren.ends_with(char::is_whitespace) {
        return None;
    }
    let acr_letters: Vec<char> = acr
        .chars()
        .filter(|c| c.is_ascii_uppercase())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if acr_letters.len() < 2 {
        return None;
    }

    let trimmed = before_paren.trim_end();
    if trimmed.is_empty()
        || trimmed.ends_with([
            '.', ',', ';', ':', '(', ')', '[', ']', '{', '}', '—', '"', '“', '”', '?',
        ])
    {
        return None;
    }

    let clause_start = trimmed
        .rfind([
            '.', ',', ';', ':', '(', ')', '[', ']', '{', '}', '—', '\n', '\r', '"', '“', '”',
        ])
        .map(|idx| idx + trimmed[idx..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    let clause = trimmed[clause_start..].trim_start();
    if clause.is_empty() {
        return None;
    }

    let mut words: Vec<(usize, String)> = Vec::new();
    let mut cur_start: Option<usize> = None;
    for (idx, ch) in clause.char_indices() {
        if ch.is_alphanumeric() {
            if cur_start.is_none() {
                cur_start = Some(idx);
            }
        } else if let Some(s) = cur_start.take() {
            words.push((s, clause[s..idx].to_lowercase()));
        }
    }
    if let Some(s) = cur_start {
        words.push((s, clause[s..].to_lowercase()));
    }

    if words.len() < 2 {
        return None;
    }

    let word_strs: Vec<&str> = words.iter().map(|(_, w)| w.as_str()).collect();
    let min_start = words.len().saturating_sub(acr_letters.len() + 3);
    for start in (0..=words.len() - 2).rev() {
        if start < min_start {
            break;
        }
        let slice = &word_strs[start..];
        let first = slice[0];
        let last = slice[slice.len() - 1];
        if is_phrase_stopword(first) || is_phrase_stopword(last) {
            continue;
        }
        if first.chars().next() != Some(acr_letters[0]) {
            continue;
        }
        if match_acronym_rec(slice, 0, &acr_letters, 0) {
            let byte_start = words[start].0;
            let phrase = clause[byte_start..].trim().to_string();
            let words_lower = words[start..].iter().map(|(_, w)| w.clone()).collect();
            return Some((phrase, words_lower));
        }
    }

    None
}

fn is_ascii_plural_of(plural: &str, singular: &str) -> bool {
    if plural.len() <= singular.len() {
        return false;
    }
    if plural.strip_suffix('s') == Some(singular) {
        return true;
    }
    if (singular.ends_with('s')
        || singular.ends_with('x')
        || singular.ends_with('z')
        || singular.ends_with("ch")
        || singular.ends_with("sh"))
        && plural.strip_suffix("es") == Some(singular)
    {
        return true;
    }
    if let Some(stem) = singular.strip_suffix('y')
        && let Some(last) = stem.as_bytes().last()
        && !matches!(last, b'a' | b'e' | b'i' | b'o' | b'u')
        && plural.strip_suffix("ies") == Some(stem)
        && plural.len() == stem.len() + 3
    {
        return true;
    }
    false
}

fn word_matches_singular_or_plural(found: &str, decl: &str) -> bool {
    found == decl
        || is_ascii_plural_of(found, decl)
        || is_ascii_plural_of(decl, found)
        || (found == "index" && decl == "indices")
        || (found == "indices" && decl == "index")
}

fn is_math_or_physics_symbol(sym: &str) -> bool {
    let char_count = sym.chars().count();
    if char_count == 0 || char_count > 16 {
        return false;
    }
    if sym
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '?' | '!' | '/'))
    {
        return false;
    }
    if sym
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '–' | '−'))
    {
        return false;
    }
    if matches!(
        sym,
        "hPa"
            | "kPa"
            | "MPa"
            | "GPa"
            | "Pa"
            | "eV"
            | "keV"
            | "MeV"
            | "GeV"
            | "TeV"
            | "kHz"
            | "MHz"
            | "GHz"
            | "Hz"
            | "kW"
            | "MW"
            | "GW"
            | "TW"
            | "PW"
            | "mW"
            | "mK"
            | "pH"
            | "mA"
            | "mV"
            | "uV"
            | "nM"
            | "uM"
            | "mM"
            | "km"
            | "cm"
            | "mm"
            | "kg"
            | "mg"
            | "yr"
            | "Sv"
            | "Dr"
            | "Mr"
            | "Ms"
            | "Vs"
            | "No"
            | "Id"
            | "Ok"
            | "St"
            | "Eq"
            | "Pt"
            | "Ch"
            | "Wb"
            | "Gy"
            | "Bq"
            | "lm"
            | "lx"
            | "sr"
            | "cd"
            | "ppm"
            | "ppb"
            | "mol"
    ) {
        return false;
    }

    // Unicode Greek letters, Mathematical Alphanumeric Symbols, Increment/Nabla/Partial.
    let has_greek_or_math_glyph = sym.chars().any(|c| {
        matches!(
            c as u32,
            0x0370..=0x03FF | 0x1F00..=0x1FFF | 0x1D400..=0x1D7FF | 0x2202 | 0x2206 | 0x2207
        )
    });
    if has_greek_or_math_glyph {
        return true;
    }

    if !sym.is_ascii() || !sym.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    if sym.chars().any(|c| matches!(c, '_' | '^' | '\'' | '′')) {
        return true;
    }
    let bytes = sym.as_bytes();
    // Short subscript-like symbol such as `S2` or `R2`.
    if bytes.len() == 2 && bytes[0].is_ascii_uppercase() && bytes[1].is_ascii_digit() {
        return true;
    }
    // Mixed-case short physics symbol starting with 2+ uppercase and ending in lowercase (e.g. `PSLy`),
    // excluding acronym plurals ending in `s` (`GHGs`, `SSTs`).
    if (3..=10).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && bytes[1].is_ascii_uppercase()
        && bytes.iter().any(|b| b.is_ascii_lowercase())
        && !sym.ends_with('s')
    {
        return true;
    }
    // 2-char uppercase+lowercase variable like `Ts` or `Qs` (units/abbreviations excluded above).
    bytes.len() == 2 && bytes[0].is_ascii_uppercase() && bytes[1].is_ascii_lowercase()
}

fn extract_preceding_symbol_term(before: &str) -> Option<(String, String)> {
    let trimmed = before.trim_end();
    if trimmed.is_empty()
        || trimmed.ends_with([
            '.', ',', ';', ':', '(', ')', '[', ']', '{', '}', '—', '"', '“', '”',
        ])
    {
        return None;
    }
    let last_token = trimmed.split_whitespace().last()?;
    let clean = last_token.trim_matches(|c: char| !c.is_alphanumeric());
    if clean.chars().count() < 3 || !clean.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    if is_symbol_term_stopword(&lower) {
        return None;
    }
    Some((clean.to_string(), lower))
}

fn hidden_caps_unit_panel_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\([a-z]\)|\bpanels?\s+[a-z]\b|\b(?:m/s|m\s*s(?:-|−)?1|s(?:-|−)1|kg|Td|hPa|kPa|Pa|km|mm|cm|nm|µm|um|yr|mol|kJ|MW|GW|ppmv|ppb|psu|dB)\b|\bp\s*[<>=]\s*0\.\d+",
        )
        .ok()
    })
    .as_ref()
}

fn read_xml_attr(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == key {
            return Some(
                wordx_span::decode_attr_value(&a)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| a.value.to_string()),
            );
        }
    }
    None
}

fn parse_xml_on_off(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match read_xml_attr(e, "w:val") {
        None => true,
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ),
    }
}

fn is_nonzero_char_spacing(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        n != 0
    } else if let Ok(f) = trimmed.parse::<f64>() {
        f != 0.0
    } else {
        trimmed != "0"
    }
}

fn is_non_100_width_scale(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let num_part = trimmed.strip_suffix('%').unwrap_or(trimmed).trim();
    if let Ok(n) = num_part.parse::<i64>() {
        n != 100
    } else if let Ok(f) = num_part.parse::<f64>() {
        (f - 100.0).abs() > f64::EPSILON
    } else {
        trimmed != "100"
    }
}

fn is_bibliography_style_name(name_or_id: &str) -> bool {
    let low = name_or_id.trim().to_ascii_lowercase();
    let compact = low.replace(' ', "");
    matches!(
        compact.as_str(),
        "bibliography" | "references" | "zoterobibliography" | "参考文献"
    )
}

#[derive(Default)]
struct ScannedParaFmt {
    inline_outline_lvl: Option<u8>,
    inline_snap_to_grid: Option<bool>,
    inline_num_id: Option<u64>,
    inline_ilvl: Option<u8>,
    in_zotero_bibl_field: bool,
    runs: Vec<ScannedRunFmt>,
}

#[derive(Default)]
struct ScannedRunFmt {
    caps: Option<bool>,
    bold: Option<bool>,
    font_ascii: Option<String>,
    font_east_asia: Option<String>,
    size_half_pt: Option<u32>,
    color: Option<String>,
    char_spacing: Option<String>,
    width_scale: Option<String>,
    text: String,
}

#[derive(Default)]
struct PendingTcFitScan {
    tc_pr_depth: usize,
    tc_pr_change_depth: usize,
    has_tc_fit_text: bool,
    first_cjk_para_idx: Option<usize>,
    first_cjk_snippet: String,
}

#[derive(Default)]
struct PendingTableScan {
    tbl_borders_present: bool,
    any_real_border: bool,
    tbl_style: Option<String>,
    para_count: usize,
    first_para_idx: Option<usize>,
}

#[cfg(test)]
fn parse_bordered_table_styles(styles_xml: &str) -> BTreeSet<String> {
    record_styles_xml_scan();
    let mut out = BTreeSet::new();
    let mut reader = Reader::from_str(styles_xml);
    let mut cur_table_id: Option<String> = None;
    let mut in_tbl_borders = false;
    let mut has_real_border = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "w:style" => {
                    let is_tbl = read_xml_attr(e, "w:type").as_deref() == Some("table");
                    cur_table_id = if is_tbl {
                        read_xml_attr(e, "w:styleId")
                    } else {
                        None
                    };
                    in_tbl_borders = false;
                    has_real_border = false;
                }
                "w:tblBorders" if cur_table_id.is_some() => in_tbl_borders = true,
                "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH" | "w:insideV"
                    if in_tbl_borders =>
                {
                    if let Some(v) = read_xml_attr(e, "w:val") {
                        let low = v.trim().to_ascii_lowercase();
                        if !low.is_empty() && low != "none" && low != "nil" {
                            has_real_border = true;
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if in_tbl_borders
                    && matches!(
                        e.name().as_ref(),
                        "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH" | "w:insideV"
                    )
                {
                    if let Some(v) = read_xml_attr(e, "w:val") {
                        let low = v.trim().to_ascii_lowercase();
                        if !low.is_empty() && low != "none" && low != "nil" {
                            has_real_border = true;
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "w:tblBorders" => in_tbl_borders = false,
                "w:style" => {
                    if let Some(id) = cur_table_id.take() {
                        if has_real_border {
                            out.insert(id.to_ascii_lowercase());
                        }
                    }
                    in_tbl_borders = false;
                    has_real_border = false;
                }
                _ => {}
            },
            _ => {}
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn apply_scan_leaf_props(
    e: &quick_xml::events::BytesStart<'_>,
    ppr_depth: usize,
    ppr_change_depth: usize,
    numpr_depth: usize,
    in_run_rpr: bool,
    rpr_change_depth: usize,
    p_stack: &[usize],
    para_scans: &mut HashMap<usize, ScannedParaFmt>,
    cur_run: &mut Option<ScannedRunFmt>,
) {
    match e.name().as_ref() {
        "w:snapToGrid" if ppr_depth == 1 && ppr_change_depth == 0 => {
            if let Some(&p_idx) = p_stack.last()
                && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_snap_to_grid = Some(parse_xml_on_off(e));
            }
        }
        "w:outlineLvl" if ppr_depth == 1 && ppr_change_depth == 0 => {
            if let (Some(&p_idx), Some(lvl)) = (
                p_stack.last(),
                read_xml_attr(e, "w:val").and_then(|v| v.trim().parse::<u8>().ok()),
            ) && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_outline_lvl = Some(lvl);
            }
        }
        "w:numId" if ppr_depth == 1 && ppr_change_depth == 0 && numpr_depth > 0 => {
            if let (Some(&p_idx), Some(nid)) = (
                p_stack.last(),
                read_xml_attr(e, "w:val").and_then(|v| v.trim().parse::<u64>().ok()),
            ) && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_num_id = Some(nid);
            }
        }
        "w:ilvl" if ppr_depth == 1 && ppr_change_depth == 0 && numpr_depth > 0 => {
            if let (Some(&p_idx), Some(ilvl)) = (
                p_stack.last(),
                read_xml_attr(e, "w:val").and_then(|v| v.trim().parse::<u8>().ok()),
            ) && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_ilvl = Some(ilvl);
            }
        }
        "w:caps" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                r.caps = Some(parse_xml_on_off(e));
            }
        }
        "w:b" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                r.bold = Some(parse_xml_on_off(e));
            }
        }
        "w:rFonts" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                if let Some(f) = read_xml_attr(e, "w:ascii").or_else(|| read_xml_attr(e, "w:hAnsi"))
                {
                    let t = f.trim();
                    if !t.is_empty() {
                        r.font_ascii = Some(t.to_string());
                    }
                }
                if let Some(ea) = read_xml_attr(e, "w:eastAsia") {
                    let t = ea.trim();
                    if !t.is_empty() {
                        r.font_east_asia = Some(t.to_string());
                    }
                }
            }
        }
        "w:sz" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                r.size_half_pt =
                    read_xml_attr(e, "w:val").and_then(|v| v.trim().parse::<u32>().ok());
            }
        }
        "w:color" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut()
                && let Some(c) = read_xml_attr(e, "w:val")
            {
                let t = c.trim();
                if !t.is_empty() && !t.eq_ignore_ascii_case("auto") {
                    r.color = Some(t.trim_start_matches('#').to_ascii_uppercase());
                }
            }
        }
        "w:spacing" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(v) = read_xml_attr(e, "w:val")
                && is_nonzero_char_spacing(&v)
                && let Some(r) = cur_run.as_mut()
            {
                r.char_spacing = Some(v.trim().to_string());
            }
        }
        "w:w" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(v) = read_xml_attr(e, "w:val")
                && is_non_100_width_scale(&v)
                && let Some(r) = cur_run.as_mut()
            {
                r.width_scale = Some(v.trim().to_string());
            }
        }
        _ => {}
    }
}

fn check_format_numbering_and_layout_rules_with_scan(
    xml: &str,
    numbering_xml: Option<&str>,
    index: &DocumentIndex,
    styles: &StylesLintCache,
    scan: &LintXmlScan,
    issues: &mut Vec<LintIssue>,
) {
    let styles_cat = styles.runtime_catalog.as_ref();
    let numbering_map = numbering_xml.and_then(|n| crate::numbering::inspect_numbering_map(n).ok());
    let toc_field_paras = collect_toc_field_para_indices(index);
    let bib_field_paras = collect_bibliography_field_para_indices(index);

    let para_scans = &scan.para_scans;
    let any_active_line_pitch = scan.any_active_line_pitch;

    issues.extend(scan.linenum_issues.iter().cloned());
    issues.extend(scan.fit_text_issues.iter().cloned());

    let re_caps = hidden_caps_unit_panel_regex();
    let mut first_heading_num_by_lvl: BTreeMap<u8, (usize, u64)> = BTreeMap::new();
    let mut any_bib_para_flagged = false;

    for p in &index.paragraphs {
        let Some(scan) = para_scans.get(&p.index) else {
            continue;
        };
        let eff_sid = p.style.as_deref().or_else(|| {
            styles_cat
                .as_ref()
                .and_then(|c| c.default_paragraph_style_id.as_deref())
        });
        let style_eff = styles_cat
            .as_ref()
            .zip(eff_sid)
            .map(|(cat, sid)| cat.resolve(sid));

        let style_is_heading = eff_sid.is_some_and(|sid| {
            styles_cat
                .as_ref()
                .map(|c| c.is_heading_style(sid))
                .unwrap_or_else(|| crate::stats::infer_heading_level_from_name(sid).is_some())
        });
        let style_is_title = eff_sid.is_some_and(|sid| {
            let low = sid.trim().to_ascii_lowercase();
            matches!(low.as_str(), "title" | "subtitle" | "标题" | "副标题")
                || style_eff
                    .as_ref()
                    .and_then(|s| s.name.as_deref())
                    .is_some_and(|n| {
                        matches!(
                            n.trim().to_ascii_lowercase().as_str(),
                            "title" | "subtitle" | "标题" | "副标题"
                        )
                    })
        });

        let trimmed = p.final_text.trim();
        let is_caption_para = is_standalone_caption_text(trimmed)
            || eff_sid.is_some_and(|sid| {
                let low = sid.trim().to_ascii_lowercase();
                low.contains("caption") || low.contains("图题") || low.contains("表题")
            })
            || style_eff
                .as_ref()
                .and_then(|s| s.name.as_deref())
                .is_some_and(|n| {
                    let low = n.trim().to_ascii_lowercase();
                    low.contains("caption") || low.contains("图题") || low.contains("表题")
                });
        let is_bib_para = scan.in_zotero_bibl_field
            || bib_field_paras.contains(&p.index)
            || eff_sid.is_some_and(is_reference_or_bibliography_style_name)
            || style_eff
                .as_ref()
                .and_then(|s| s.name.as_deref())
                .is_some_and(is_reference_or_bibliography_style_name)
            || is_standalone_reference_entry(trimmed, p.span.slice(xml));

        // 1. FMT_STRAY_OUTLINE_LVL: inline <w:outlineLvl w:val="0..8"/> on non-heading / caption / bib paragraph.
        if let Some(lvl) = scan.inline_outline_lvl {
            let is_preserved_numbered_heading = !p.in_table
                && !is_caption_para
                && !is_bib_para
                && is_explicit_numbered_heading_text(trimmed);
            if lvl <= 8
                && ((!style_is_heading && !is_preserved_numbered_heading)
                    || is_caption_para
                    || is_bib_para)
            {
                issues.push(LintIssue {
                    code: "FMT_STRAY_OUTLINE_LVL".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message: format!(
                        "non-heading paragraph carries inline <w:outlineLvl w:val=\"{lvl}\"/>; clear with `wordx format para --para p{} --outline-lvl clear`",
                        p.index
                    ),
                    snippet: trimmed.chars().take(100).collect(),
                });
            }
        }

        // 2. FMT_HIDDEN_ALL_CAPS: active <w:caps/> on non-heading runs with lowercase units/panels.
        if !style_is_heading && !style_is_title {
            let style_caps = style_eff.as_ref().and_then(|s| s.caps).unwrap_or(false);
            let mut matched_run_snippet: Option<String> = None;
            for r in &scan.runs {
                if r.text.is_empty() {
                    continue;
                }
                let eff_caps = r.caps.unwrap_or(style_caps);
                if eff_caps && re_caps.is_some_and(|re| re.is_match(&r.text)) {
                    matched_run_snippet = Some(r.text.chars().take(100).collect());
                    break;
                }
            }
            if let Some(snippet) = matched_run_snippet {
                issues.push(LintIssue {
                    code: "FMT_HIDDEN_ALL_CAPS".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message: format!(
                        "hidden <w:caps/> on non-heading run alters lowercase units or panel markers; clear with `wordx format text --para p{} --caps clear`",
                        p.index
                    ),
                    snippet,
                });
            }
        }

        // 3. CJK_LAYOUT_DRIFT (bibliography snapToGrid under active docGrid linePitch).
        if any_active_line_pitch {
            let style_is_bib = eff_sid.is_some_and(|sid| {
                is_bibliography_style_name(sid)
                    || style_eff
                        .as_ref()
                        .and_then(|s| s.name.as_deref())
                        .is_some_and(is_bibliography_style_name)
            });
            if scan.in_zotero_bibl_field || style_is_bib {
                let eff_snap = scan
                    .inline_snap_to_grid
                    .or_else(|| style_eff.as_ref().and_then(|s| s.snap_to_grid));
                if eff_snap != Some(false) {
                    any_bib_para_flagged = true;
                    issues.push(LintIssue {
                        code: "CJK_LAYOUT_DRIFT".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: Some(p.index),
                        message: format!(
                            "active <w:docGrid w:linePitch> with bibliography paragraph missing <w:snapToGrid w:val=\"0\"/> causes line-pitch drift at p{}",
                            p.index
                        ),
                        snippet: p.final_text.trim().chars().take(100).collect(),
                    });
                }
            }
        }

        // 3b. CJK_TABLE_FIT_TEXT: CJK runs inside tables carrying hardcoded w:spacing or w:w scaling.
        if p.in_table {
            let mut drift_details: Vec<String> = Vec::new();
            let mut drift_snippet: Option<String> = None;
            for r in &scan.runs {
                if !r.text.chars().any(is_cjk_char) {
                    continue;
                }
                if r.char_spacing.is_none() && r.width_scale.is_none() {
                    continue;
                }
                if let Some(ref sp) = r.char_spacing {
                    let item = format!("w:spacing w:val=\"{sp}\"");
                    if !drift_details.contains(&item) {
                        drift_details.push(item);
                    }
                }
                if let Some(ref w) = r.width_scale {
                    let item = format!("w:w w:val=\"{w}\"");
                    if !drift_details.contains(&item) {
                        drift_details.push(item);
                    }
                }
                if drift_snippet.is_none() {
                    drift_snippet = Some(r.text.trim().chars().take(100).collect());
                }
            }
            if let Some(snippet) = drift_snippet {
                issues.push(LintIssue {
                    code: "CJK_TABLE_FIT_TEXT".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message: format!(
                        "CJK run inside table carries hardcoded {} at p{}; clear with `wordx format text --clear-char-spacing` (or `wordx table props --fit-text false` if <w:tcFitText/> is set)",
                        drift_details.join(", "),
                        p.index
                    ),
                    snippet,
                });
            }
        }

        // 4. NUM_FONT_DESYNC & 5. NUM_DUPLICATE_HEADING for heading paragraphs.
        let eff_outline_lvl = if scan.inline_outline_lvl.is_some_and(|l| l >= 9) {
            None
        } else {
            scan.inline_outline_lvl
                .filter(|&l| l <= 8)
                .or_else(|| {
                    style_eff
                        .as_ref()
                        .and_then(|s| s.outline_lvl)
                        .filter(|&l| l <= 8)
                })
                .or_else(|| {
                    if style_eff
                        .as_ref()
                        .and_then(|s| s.outline_lvl)
                        .is_some_and(|l| l >= 9)
                    {
                        None
                    } else {
                        eff_sid
                            .and_then(crate::stats::infer_heading_level_from_name)
                            .and_then(|lvl| u8::try_from(lvl.saturating_sub(1)).ok())
                            .or_else(|| {
                                style_eff
                                    .as_ref()
                                    .and_then(|s| s.name.as_deref())
                                    .and_then(crate::stats::infer_heading_level_from_name)
                                    .and_then(|lvl| u8::try_from(lvl.saturating_sub(1)).ok())
                            })
                    }
                })
        };

        let is_normal_like_style = match eff_sid {
            None => true,
            Some(sid) => {
                let low = sid.trim().to_ascii_lowercase();
                matches!(
                    low.as_str(),
                    "normal" | "a" | "bodytext" | "body text" | "正文"
                ) || style_eff
                    .as_ref()
                    .and_then(|s| s.name.as_deref())
                    .is_some_and(|n| {
                        matches!(
                            n.trim().to_ascii_lowercase().as_str(),
                            "normal" | "body text" | "正文"
                        )
                    })
            }
        };
        if !p.in_table
            && !p.in_textbox
            && !style_is_heading
            && !style_is_title
            && eff_outline_lvl.is_none()
            && is_normal_like_style
            && !toc_field_paras.contains(&p.index)
            && !is_caption_para
            && !is_bib_para
            && is_explicit_numbered_heading_text(trimmed)
        {
            let style_bold = style_eff.as_ref().and_then(|s| s.bold).unwrap_or(false);
            let mut saw_non_empty_run = false;
            let all_bold = scan
                .runs
                .iter()
                .filter(|r| !r.text.trim().is_empty())
                .all(|r| {
                    saw_non_empty_run = true;
                    r.bold.unwrap_or(style_bold)
                });
            if saw_non_empty_run && all_bold {
                issues.push(LintIssue {
                    code: "FMT_TOC_PSEUDO_HEADING".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: Some(p.index),
                    message: format!(
                        "bold Normal-style numbered pseudo-heading at p{} lacks Heading style or <w:outlineLvl>; apply a Heading style so it appears in TOC/Outline",
                        p.index
                    ),
                    snippet: trimmed.chars().take(100).collect(),
                });
            }
        }

        if let Some(olvl) = eff_outline_lvl {
            let eff_nid = scan
                .inline_num_id
                .or_else(|| style_eff.as_ref().and_then(|s| s.num_id));
            let eff_ilvl = scan
                .inline_ilvl
                .or_else(|| style_eff.as_ref().and_then(|s| s.ilvl))
                .unwrap_or(olvl);

            if let Some(nid) = eff_nid.filter(|&n| n > 0) {
                // NUM_DUPLICATE_HEADING: disconnected numIds at the same outline level.
                match first_heading_num_by_lvl.get(&olvl).copied() {
                    None => {
                        first_heading_num_by_lvl.insert(olvl, (p.index, nid));
                    }
                    Some((first_idx, first_nid)) if first_nid != nid => {
                        let override_note = numbering_map
                            .as_ref()
                            .and_then(|nm| nm.num_start_overrides.get(&(nid, eff_ilvl)))
                            .map(|s| format!(" (startOverride={s})"))
                            .unwrap_or_default();
                        issues.push(LintIssue {
                            code: "NUM_DUPLICATE_HEADING".to_string(),
                            severity: LintSeverity::Warning,
                            para_idx: Some(p.index),
                            message: format!(
                                "outline level {} heading uses disconnected numId={}{} instead of numId={} (seen at p{}), resetting numbering",
                                olvl + 1,
                                nid,
                                override_note,
                                first_nid,
                                first_idx
                            ),
                            snippet: p.final_text.trim().chars().take(100).collect(),
                        });
                    }
                    _ => {}
                }

                // NUM_FONT_DESYNC: compare <w:lvl><w:rPr> vs heading runs/style.
                if let Some(ref nm) = numbering_map {
                    let abs_id_opt = nm.num_to_abstract.get(&nid).copied();
                    let lvl_info =
                        abs_id_opt.and_then(|abs_id| nm.abstract_levels.get(&(abs_id, eff_ilvl)));
                    if let Some(lvl) = lvl_info {
                        let first_text_run = scan.runs.iter().find(|r| !r.text.trim().is_empty());
                        let head_font = first_text_run
                            .and_then(|r| r.font_ascii.as_deref())
                            .or_else(|| style_eff.as_ref().and_then(|s| s.font_ascii.as_deref()));
                        let head_ea = first_text_run
                            .and_then(|r| r.font_east_asia.as_deref())
                            .or_else(|| {
                                style_eff.as_ref().and_then(|s| s.font_east_asia.as_deref())
                            });
                        let head_size = first_text_run
                            .and_then(|r| r.size_half_pt)
                            .or_else(|| style_eff.as_ref().and_then(|s| s.size_half_pt));
                        let head_color = first_text_run
                            .and_then(|r| r.color.as_deref())
                            .or_else(|| style_eff.as_ref().and_then(|s| s.color.as_deref()));

                        let lvl_eff_font = lvl
                            .font_ascii
                            .as_deref()
                            .or_else(|| style_eff.as_ref().and_then(|s| s.font_ascii.as_deref()));
                        let lvl_eff_ea = lvl.font_east_asia.as_deref().or_else(|| {
                            style_eff.as_ref().and_then(|s| s.font_east_asia.as_deref())
                        });
                        let lvl_eff_size = lvl
                            .size_half_pt
                            .or_else(|| style_eff.as_ref().and_then(|s| s.size_half_pt));
                        let lvl_eff_color = lvl
                            .color
                            .as_deref()
                            .or_else(|| style_eff.as_ref().and_then(|s| s.color.as_deref()));

                        let mut diffs: Vec<String> = Vec::new();
                        if let (Some(hf), Some(lf)) = (head_font, lvl_eff_font) {
                            if !hf.eq_ignore_ascii_case(lf) {
                                diffs.push(format!("font '{lf}' != '{hf}'"));
                            }
                        }
                        if let (Some(hea), Some(lea)) = (head_ea, lvl_eff_ea) {
                            if !hea.eq_ignore_ascii_case(lea) {
                                diffs.push(format!("eastAsia '{lea}' != '{hea}'"));
                            }
                        }
                        if let (Some(hs), Some(ls)) = (head_size, lvl_eff_size) {
                            if hs != ls {
                                diffs.push(format!(
                                    "size {}pt != {}pt",
                                    ls as f32 / 2.0,
                                    hs as f32 / 2.0
                                ));
                            }
                        }
                        if let (Some(hc), Some(lc)) = (head_color, lvl_eff_color) {
                            if !hc.eq_ignore_ascii_case(lc) {
                                diffs.push(format!("color #{lc} != #{hc}"));
                            }
                        }
                        if !diffs.is_empty() {
                            issues.push(LintIssue {
                                code: "NUM_FONT_DESYNC".to_string(),
                                severity: LintSeverity::Warning,
                                para_idx: Some(p.index),
                                message: format!(
                                    "heading numbering level (ilvl={eff_ilvl}) in numbering.xml differs from heading typography ({}); pass --sync-numbering",
                                    diffs.join(", ")
                                ),
                                snippet: p.final_text.trim().chars().take(100).collect(),
                            });
                        }
                    }
                }
            }
        }
    }

    // If Bibliography style exists in styles.xml without snapToGrid="0" while docGrid linePitch is active,
    // flag even when no Bibliography paragraphs have been populated yet.
    if any_active_line_pitch && !any_bib_para_flagged {
        if let Some(ref cat) = styles_cat {
            for sid in cat.styles.keys() {
                let info = cat.resolve(sid);
                let is_bib = is_bibliography_style_name(sid)
                    || info.name.as_deref().is_some_and(is_bibliography_style_name);
                if is_bib && info.snap_to_grid != Some(false) {
                    issues.push(LintIssue {
                        code: "CJK_LAYOUT_DRIFT".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: None,
                        message: format!(
                            "active <w:docGrid w:linePitch> with Bibliography style '{sid}' missing <w:snapToGrid w:val=\"0\"/>"
                        ),
                        snippet: sid.clone(),
                    });
                }
            }
        }
    }

    // 6. TOC_STYLE_DRIFT: when document contains a TOC field and styles.xml defines TOC 1..3,
    // verify right-aligned dot-leader <w:tabs> and portable (non-OS-specific) fonts.
    if styles.has_styles_xml && has_toc_field(index) {
        audit_toc_styles_with_catalog(&styles.toc_catalog, issues);
    }
}

fn is_any_toc_field_instr(instr: &str) -> bool {
    let mut parts = instr.split_whitespace();
    let Some(kw) = parts.next() else {
        return false;
    };
    matches!(kw.to_ascii_uppercase().as_str(), "TOC" | "TOF" | "LOT")
}

fn is_heading_toc_field_instr(instr: &str) -> bool {
    let mut parts = instr.split_whitespace();
    let Some(kw) = parts.next() else {
        return false;
    };
    if !kw.eq_ignore_ascii_case("TOC") {
        return false;
    }
    !parts.any(|tok| {
        tok.eq_ignore_ascii_case(r"\c") || tok.to_ascii_lowercase().starts_with(r#"\c""#)
    })
}

fn has_toc_field(index: &DocumentIndex) -> bool {
    index
        .fields
        .iter()
        .any(|f| is_heading_toc_field_instr(&f.instr_text))
}

fn collect_toc_field_para_indices(index: &DocumentIndex) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for field in &index.fields {
        if !is_any_toc_field_instr(&field.instr_text) {
            continue;
        }
        match (field.para_idx, field.end_para_idx) {
            (Some(start), Some(end)) if start <= end => {
                for idx in start..=end {
                    out.insert(idx);
                }
            }
            (Some(start), _) => {
                out.insert(start);
            }
            _ => {}
        }
    }
    out
}

fn is_toc_1_to_3_style(style_id: &str, name: Option<&str>) -> bool {
    let matches_key = |raw: &str| {
        let compact: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '_' && *c != '-')
            .collect();
        matches!(
            compact.as_str(),
            "toc1" | "toc2" | "toc3" | "目录1" | "目录2" | "目录3"
        )
    };
    matches_key(style_id) || name.is_some_and(matches_key)
}

#[derive(Default)]
struct TocStyleNode {
    name: Option<String>,
    based_on: Option<String>,
    has_right_dot_leader_tab: bool,
    clears_tabs: bool,
    font_ascii: Option<String>,
    font_hansi: Option<String>,
    font_east_asia: Option<String>,
    font_cs: Option<String>,
}

#[derive(Default)]
struct TocStylesCatalog {
    default_ascii: Option<String>,
    default_hansi: Option<String>,
    default_east_asia: Option<String>,
    default_cs: Option<String>,
    styles: BTreeMap<String, TocStyleNode>,
}

#[cfg(test)]
fn parse_toc_styles_catalog(styles_xml: &str) -> TocStylesCatalog {
    record_styles_xml_scan();
    let mut cat = TocStylesCatalog::default();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut in_doc_defaults = false;
    let mut in_rpr_default = false;
    let mut in_default_rpr = false;

    let mut in_style = false;
    let mut style_depth = 0usize;
    let mut cur_id = String::new();
    let mut cur_is_para = true;
    let mut cur_node = TocStyleNode::default();
    let mut in_style_ppr = false;
    let mut in_style_tabs = false;
    let mut in_style_rpr = false;

    let record_rfonts = |e: &quick_xml::events::BytesStart<'_>,
                         ascii: &mut Option<String>,
                         hansi: &mut Option<String>,
                         east_asia: &mut Option<String>,
                         cs: &mut Option<String>| {
        if let Some(v) = read_xml_attr(e, "w:ascii") {
            let t = v.trim();
            if !t.is_empty() && ascii.is_none() {
                *ascii = Some(t.to_string());
            }
        }
        if let Some(v) = read_xml_attr(e, "w:hAnsi") {
            let t = v.trim();
            if !t.is_empty() && hansi.is_none() {
                *hansi = Some(t.to_string());
            }
        }
        if let Some(v) = read_xml_attr(e, "w:eastAsia") {
            let t = v.trim();
            if !t.is_empty() && east_asia.is_none() {
                *east_asia = Some(t.to_string());
            }
        }
        if let Some(v) = read_xml_attr(e, "w:cs") {
            let t = v.trim();
            if !t.is_empty() && cs.is_none() {
                *cs = Some(t.to_string());
            }
        }
    };

    let record_tab = |e: &quick_xml::events::BytesStart<'_>, node: &mut TocStyleNode| {
        let val = read_xml_attr(e, "w:val")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if val == "clear" {
            node.clears_tabs = true;
            return;
        }
        let leader = read_xml_attr(e, "w:leader")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let pos_ok = read_xml_attr(e, "w:pos")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .is_some_and(|p| p > 0);
        if val == "right" && leader == "dot" && pos_ok {
            node.has_right_dot_leader_tab = true;
        }
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "w:docDefaults" {
                    in_doc_defaults = true;
                } else if in_doc_defaults {
                    match qn.as_ref() {
                        "w:rPrDefault" => in_rpr_default = true,
                        "w:rPr" if in_rpr_default => in_default_rpr = true,
                        "w:rFonts" if in_default_rpr => record_rfonts(
                            e,
                            &mut cat.default_ascii,
                            &mut cat.default_hansi,
                            &mut cat.default_east_asia,
                            &mut cat.default_cs,
                        ),
                        _ => {}
                    }
                } else if qn.as_ref() == "w:style" && !in_style {
                    in_style = true;
                    style_depth = 1;
                    cur_id = read_xml_attr(e, "w:styleId").unwrap_or_default();
                    cur_is_para = read_xml_attr(e, "w:type")
                        .is_none_or(|t| t.trim().eq_ignore_ascii_case("paragraph"));
                    cur_node = TocStyleNode::default();
                    in_style_ppr = false;
                    in_style_tabs = false;
                    in_style_rpr = false;
                } else if in_style {
                    style_depth += 1;
                    if style_depth == 2 {
                        match qn.as_ref() {
                            "w:name" => cur_node.name = read_xml_attr(e, "w:val"),
                            "w:basedOn" => cur_node.based_on = read_xml_attr(e, "w:val"),
                            "w:pPr" => in_style_ppr = true,
                            "w:rPr" => in_style_rpr = true,
                            _ => {}
                        }
                    } else if in_style_ppr && style_depth == 3 && qn.as_ref() == "w:tabs" {
                        in_style_tabs = true;
                    } else if in_style_tabs && style_depth == 4 && qn.as_ref() == "w:tab" {
                        record_tab(e, &mut cur_node);
                    } else if in_style_rpr && style_depth == 3 && qn.as_ref() == "w:rFonts" {
                        record_rfonts(
                            e,
                            &mut cur_node.font_ascii,
                            &mut cur_node.font_hansi,
                            &mut cur_node.font_east_asia,
                            &mut cur_node.font_cs,
                        );
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                if in_doc_defaults {
                    if in_default_rpr && qn.as_ref() == "w:rFonts" {
                        record_rfonts(
                            e,
                            &mut cat.default_ascii,
                            &mut cat.default_hansi,
                            &mut cat.default_east_asia,
                            &mut cat.default_cs,
                        );
                    }
                } else if in_style {
                    if style_depth == 1 {
                        match qn.as_ref() {
                            "w:name" => cur_node.name = read_xml_attr(e, "w:val"),
                            "w:basedOn" => cur_node.based_on = read_xml_attr(e, "w:val"),
                            _ => {}
                        }
                    } else if in_style_tabs && style_depth == 3 && qn.as_ref() == "w:tab" {
                        record_tab(e, &mut cur_node);
                    } else if in_style_rpr && style_depth == 2 && qn.as_ref() == "w:rFonts" {
                        record_rfonts(
                            e,
                            &mut cur_node.font_ascii,
                            &mut cur_node.font_hansi,
                            &mut cur_node.font_east_asia,
                            &mut cur_node.font_cs,
                        );
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if in_doc_defaults {
                    match qn.as_ref() {
                        "w:rPr" => in_default_rpr = false,
                        "w:rPrDefault" => in_rpr_default = false,
                        "w:docDefaults" => in_doc_defaults = false,
                        _ => {}
                    }
                } else if in_style {
                    match qn.as_ref() {
                        "w:tabs" if in_style_tabs => in_style_tabs = false,
                        "w:pPr" if style_depth == 2 => {
                            in_style_ppr = false;
                            in_style_tabs = false;
                        }
                        "w:rPr" if style_depth == 2 => in_style_rpr = false,
                        _ => {}
                    }
                    style_depth = style_depth.saturating_sub(1);
                    if style_depth == 0 {
                        in_style = false;
                        if cur_is_para && !cur_id.is_empty() {
                            cat.styles
                                .insert(std::mem::take(&mut cur_id), std::mem::take(&mut cur_node));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    cat
}

fn audit_toc_styles_with_catalog(cat: &TocStylesCatalog, issues: &mut Vec<LintIssue>) {
    for (sid, node) in &cat.styles {
        if !is_toc_1_to_3_style(sid, node.name.as_deref()) {
            continue;
        }

        let mut has_right_dot_tab = false;
        let mut child_cleared_tabs = false;
        let mut ascii: Option<&str> = None;
        let mut hansi: Option<&str> = None;
        let mut east_asia: Option<&str> = None;
        let mut cs: Option<&str> = None;

        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut cur = Some(sid.as_str());
        for hop in 0..32 {
            let Some(id) = cur else {
                break;
            };
            if !visited.insert(id) {
                break;
            }
            let Some(st) = cat.styles.get(id) else {
                break;
            };
            if st.has_right_dot_leader_tab && !(hop > 0 && child_cleared_tabs) {
                has_right_dot_tab = true;
            }
            if hop == 0 && st.clears_tabs && !st.has_right_dot_leader_tab {
                child_cleared_tabs = true;
            }
            if ascii.is_none() {
                ascii = st.font_ascii.as_deref();
            }
            if hansi.is_none() {
                hansi = st.font_hansi.as_deref();
            }
            if east_asia.is_none() {
                east_asia = st.font_east_asia.as_deref();
            }
            if cs.is_none() {
                cs = st.font_cs.as_deref();
            }
            cur = st.based_on.as_deref();
        }

        ascii = ascii.or(cat.default_ascii.as_deref());
        hansi = hansi.or(cat.default_hansi.as_deref());
        east_asia = east_asia.or(cat.default_east_asia.as_deref());
        cs = cs.or(cat.default_cs.as_deref());

        let mut drift_fonts: BTreeSet<String> = BTreeSet::new();
        for f in [ascii, hansi, east_asia, cs].into_iter().flatten() {
            if classify_os_specific_font(f).is_some() {
                drift_fonts.insert(f.to_string());
            }
        }

        let mut reasons: Vec<String> = Vec::new();
        if !has_right_dot_tab {
            reasons.push("lacks right-aligned dot-leader <w:tabs>".to_string());
        }
        if !drift_fonts.is_empty() {
            let fonts_list: Vec<String> = drift_fonts.into_iter().collect();
            reasons.push(format!(
                "uses non-portable OS font(s): {}",
                fonts_list.join(", ")
            ));
        }

        if !reasons.is_empty() {
            let display = node.name.as_deref().unwrap_or(sid.as_str());
            issues.push(LintIssue {
                code: "TOC_STYLE_DRIFT".to_string(),
                severity: LintSeverity::Warning,
                para_idx: None,
                message: format!(
                    "TOC style '{}' ({sid}) {}; run `wordx format toc` to lock portable fonts and dot-leader tab stops",
                    display,
                    reasons.join("; ")
                ),
                snippet: sid.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_document_fonts_flags_os_specific_and_allows_portable_and_cambria_math() {
        let portable_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr><w:t>Hello</w:t></w:r>"#,
            r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let rep_ok = audit_document_fonts(portable_doc, None);
        assert!(rep_ok.portable_only);
        assert!(rep_ok.drift_warnings.is_empty());
        let idx_ok = DocumentIndex::parse(portable_doc).unwrap();
        assert!(lint_document(portable_doc, &idx_ok, LintProfile::Nature).is_empty());

        let drift_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="微软雅黑"/></w:rPr><w:t>Windows drift</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Aptos" w:eastAsia="PingFang SC"/></w:rPr><w:t>macOS drift</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:rPr><w:rFonts w:ascii="Calibri Light" w:cs="Segoe UI"/></w:rPr></w:style></w:styles>"#;

        let rep_drift = audit_document_fonts(drift_doc, Some(styles));
        assert!(!rep_drift.portable_only);
        let flagged: Vec<&str> = rep_drift
            .fonts
            .iter()
            .filter(|f| f.os_specific)
            .map(|f| f.name.as_str())
            .collect();
        assert!(flagged.contains(&"Calibri"));
        assert!(flagged.contains(&"微软雅黑"));
        assert!(flagged.contains(&"Aptos"));
        assert!(flagged.contains(&"PingFang SC"));
        assert!(flagged.contains(&"Calibri Light"));
        assert!(flagged.contains(&"Segoe UI"));
        assert!(
            rep_drift
                .drift_warnings
                .iter()
                .all(|w| w.code == "FONT_PLATFORM_DRIFT" && w.severity == LintSeverity::Warning)
        );

        let idx_drift = DocumentIndex::parse(drift_doc).unwrap();
        let lint_issues = lint_document(drift_doc, &idx_drift, LintProfile::General);
        assert!(lint_issues.iter().any(|i| i.code == "FONT_PLATFORM_DRIFT"));

        let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t> leading</w:t></w:r></w:p></w:body></w:document>"#;
        let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
        let combined =
            lint_document_with_styles(clean_doc, Some(styles), &idx_clean, LintProfile::General);
        assert!(combined.iter().any(|i| i.code == "W001"));
        assert!(
            combined
                .iter()
                .any(|i| i.code == "FONT_PLATFORM_DRIFT" && i.snippet.contains("Segoe UI"))
        );
    }

    #[test]
    fn cjk_layout_drift_warns_without_doc_grid_or_east_asia_and_passes_when_fixed() {
        let bad_cjk = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><w:t>这是一段用于跨平台学术排版网格与东亚字体检测的中文测试正文，超过二十个汉字字符。</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let idx_bad = DocumentIndex::parse(bad_cjk).unwrap();
        let issues_bad = lint_document(bad_cjk, &idx_bad, LintProfile::Academic);
        let cjk_warnings: Vec<&LintIssue> = issues_bad
            .iter()
            .filter(|i| i.code == "CJK_LAYOUT_DRIFT")
            .collect();
        assert_eq!(cjk_warnings.len(), 2);
        assert!(cjk_warnings.iter().any(|i| i.message.contains("docGrid")));
        assert!(
            cjk_warnings
                .iter()
                .any(|i| i.message.contains("w:eastAsia"))
        );

        let good_cjk = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>这是一段用于跨平台学术排版网格与东亚字体检测的中文测试正文，超过二十个汉字字符。</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:docGrid w:type="linesAndChars" w:linePitch="317" w:charSpace="9807"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let idx_good = DocumentIndex::parse(good_cjk).unwrap();
        let issues_good = lint_document(good_cjk, &idx_good, LintProfile::Academic);
        assert!(!issues_good.iter().any(|i| i.code == "CJK_LAYOUT_DRIFT"));
    }

    #[test]
    fn lint_academic_prechecks_and_cached_regexes_work() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Clean academic sentence with 1990–2020 and −3.5 and p &lt; 0.01.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>From 1990-2020 the trend was -2.5 (P &lt; 0.05).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document(doc, &idx, LintProfile::Academic);
        assert!(issues.iter().all(|i| i.para_idx == Some(1)));
        assert_eq!(issues.iter().filter(|i| i.code == "W005").count(), 2);
        assert_eq!(issues.iter().filter(|i| i.code == "W006").count(), 1);
    }

    #[test]
    fn pagination_lint_pag001_and_pag002_resolve_based_on_inheritance() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomHeadingGood"><w:name w:val="Custom Heading Good"/><w:basedOn w:val="Heading1"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomHeadingBad"><w:name w:val="Custom Heading Bad"/><w:basedOn w:val="Heading2"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="NoWidowBase"><w:name w:val="No Widow Base"/><w:pPr><w:widowControl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="NoWidowChild"><w:name w:val="No Widow Child"/><w:basedOn w:val="NoWidowBase"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="CustomHeadingGood"/></w:pPr><w:r><w:t>1. Inherited KeepNext Heading</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="CustomHeadingBad"/></w:pPr><w:r><w:t>1.1 Missing KeepNext Heading</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="CustomHeadingGood"/><w:keepNext w:val="0"/></w:pPr><w:r><w:t>2. Overridden Off Heading</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="NoWidowChild"/></w:pPr><w:r><w:t>Inherited widowControl=0 body.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="NoWidowChild"/><w:widowControl w:val="1"/></w:pPr><w:r><w:t>Overridden widowControl=1 body.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);

        let pag001_paras: Vec<Option<usize>> = issues
            .iter()
            .filter(|i| i.code == "PAG001")
            .map(|i| i.para_idx)
            .collect();
        assert_eq!(pag001_paras, vec![Some(1), Some(2)]);

        let pag002_paras: Vec<Option<usize>> = issues
            .iter()
            .filter(|i| i.code == "PAG002")
            .map(|i| i.para_idx)
            .collect();
        assert_eq!(pag002_paras, vec![Some(3)]);
    }

    #[test]
    fn lint_document_emits_omml002_and_omml003_for_math_runs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Equation:</w:t></w:r><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr><m:t>x-y</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document(doc, &idx, LintProfile::Academic);
        assert!(
            issues
                .iter()
                .any(|i| i.code == "OMML002" && i.para_idx == Some(0))
        );
        assert!(
            issues
                .iter()
                .any(|i| i.code == "OMML003" && i.para_idx == Some(0))
        );
    }

    #[test]
    fn submission_profile_detects_sub001_to_sub004_leak_hazards() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>TODO secret note</w:t></w:r></w:p>"#,
            r#"<w:p><w:ins w:id="1" w:author="Reviewer" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Draft edit.</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:commentRangeStart w:id="0"/><w:r><w:t>Anchored claim.</w:t></w:r><w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let core_xml = concat!(
            r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
            r#"<dc:creator>Alice Researcher</dc:creator><cp:lastModifiedBy>Bob Lab</cp:lastModifiedBy>"#,
            r#"</cp:coreProperties>"#,
        );
        let app_xml = concat!(
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
            r#"<Company>Ocean Institute</Company>"#,
            r#"</Properties>"#,
        );
        let comments_xml = concat!(
            r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:comment w:id="0" w:author="Reviewer" w:date="2026-01-01T00:00:00Z"><w:p><w:r><w:t>Check stat</w:t></w:r></w:p></w:comment>"#,
            r#"</w:comments>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let mut issues = lint_document(doc, &idx, LintProfile::Submission);
        issues.extend(lint_submission_package_parts(
            doc,
            &idx,
            Some(core_xml),
            Some(app_xml),
            Some(comments_xml),
            None,
        ));

        for code in ["SUB001", "SUB002", "SUB003", "SUB004"] {
            assert!(
                issues
                    .iter()
                    .any(|i| i.code == code && i.severity == LintSeverity::Error),
                "expected error {code}, got {issues:?}"
            );
        }
        // SUB003 should not be duplicated across document anchors + comments.xml.
        assert_eq!(issues.iter().filter(|i| i.code == "SUB003").count(), 1);
    }

    #[test]
    fn academic_profile_does_not_emit_sub004_when_only_docprops_exist() {
        let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Clean manuscript text.</w:t></w:r></w:p></w:body></w:document>"#;
        let idx = DocumentIndex::parse(clean_doc).unwrap();
        let academic_issues = lint_document(clean_doc, &idx, LintProfile::Academic);
        assert!(
            academic_issues.is_empty(),
            "unexpected issues: {academic_issues:?}"
        );
    }

    #[test]
    fn lint_emits_xref001_broken_refs_and_xref002_orphan_captions_and_passes_when_fixed() {
        let bad_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Broken page ref: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _GoneTarget \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>4</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> and broken ref: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _MissingFig \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 9</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 1. Referenced figure.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See Figure 1 for context.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 2. Unreferenced orphan figure.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1. Unreferenced orphan table.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx_bad = DocumentIndex::parse(bad_doc).unwrap();
        let issues_bad = lint_document(bad_doc, &idx_bad, LintProfile::Academic);
        let xref001: Vec<&LintIssue> = issues_bad.iter().filter(|i| i.code == "XREF001").collect();
        let xref002: Vec<&LintIssue> = issues_bad.iter().filter(|i| i.code == "XREF002").collect();
        assert_eq!(xref001.len(), 2, "issues: {issues_bad:?}");
        assert!(xref001.iter().all(|i| i.severity == LintSeverity::Error));
        assert!(
            xref001
                .iter()
                .any(|i| i.message.contains("PAGEREF") && i.message.contains("_GoneTarget"))
        );
        assert!(
            xref001
                .iter()
                .any(|i| i.message.contains("REF") && i.message.contains("_MissingFig"))
        );
        assert_eq!(xref002.len(), 2, "issues: {issues_bad:?}");
        assert!(xref002.iter().all(|i| i.severity == LintSeverity::Warning));
        assert!(xref002.iter().any(|i| i.message.contains("Figure 2")));
        assert!(xref002.iter().any(|i| i.message.contains("Table 1")));

        let good_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _Fig2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 2</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> on page </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _Fig2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> and Table 1.</w:t></w:r></w:p>"#,
            r#"<w:p><w:bookmarkStart w:id="1" w:name="_Fig2"/><w:r><w:t>Figure 2. Referenced figure.</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1. Referenced table.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx_good = DocumentIndex::parse(good_doc).unwrap();
        let issues_good = lint_document(good_doc, &idx_good, LintProfile::Academic);
        assert!(
            !issues_good
                .iter()
                .any(|i| i.code == "XREF001" || i.code == "XREF002"),
            "{issues_good:?}"
        );
    }

    #[test]
    fn lint_font_table_emits_font001_broken_embed_and_font002_submission_only() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>Safe</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="CustomDisplay"/></w:rPr><w:t>Custom</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let ft_xml = concat!(
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:font w:name="BrokenFont"><w:embedRegular r:id="rId1"/></w:font>"#,
            r#"</w:fonts>"#,
        );
        let ft_rels = concat!(
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/gone.odttf"/>"#,
            r#"</Relationships>"#,
        );
        let parts = vec![
            "word/document.xml".to_string(),
            "word/fontTable.xml".to_string(),
        ];

        let gen_issues = lint_font_table_parts(
            Some(ft_xml),
            Some(ft_rels),
            doc,
            None,
            &parts,
            LintProfile::General,
        );
        assert!(
            gen_issues
                .iter()
                .any(|i| i.code == "FONT001" && i.severity == LintSeverity::Error)
        );
        assert!(!gen_issues.iter().any(|i| i.code == "FONT002"));

        let sub = lint_font_table_parts(
            Some(ft_xml),
            Some(ft_rels),
            doc,
            None,
            &parts,
            LintProfile::Submission,
        );
        assert!(sub.iter().any(|i| i.code == "FONT001"));
        assert!(
            sub.iter()
                .any(|i| i.code == "FONT002" && i.message.contains("CustomDisplay"))
        );
        assert!(
            !sub.iter()
                .any(|i| i.code == "FONT002" && i.message.contains("Times New Roman"))
        );
    }

    #[test]
    fn lint_detects_naked_superscript_citations_and_superscript_leaks_cleanly() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Jane Doe</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Example University</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Flux 10</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r><w:r><w:t xml:space="preserve"> m s</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−1</w:t></w:r><w:r><w:t xml:space="preserve"> on 2</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>nd</w:t></w:r><w:r><w:t xml:space="preserve"> run at 25</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>°</w:t></w:r><w:r><w:t>C.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Circulation weakened</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>40–42</w:t></w:r><w:r><w:t xml:space="preserve"> and</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t xml:space="preserve"> this phrase leaked </w:t></w:r><w:r><w:t>into prose.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
        let naked: Vec<&LintIssue> = nature_issues
            .iter()
            .filter(|i| i.code == "CITE_NAKED_SUPERSCRIPT")
            .collect();
        let leaks: Vec<&LintIssue> = nature_issues
            .iter()
            .filter(|i| i.code == "FMT_SUPERSCRIPT_LEAK")
            .collect();
        assert_eq!(naked.len(), 1, "issues: {nature_issues:?}");
        assert_eq!(naked[0].para_idx, Some(3));
        assert!(naked[0].message.contains("40–42"));
        assert_eq!(leaks.len(), 1, "issues: {nature_issues:?}");
        assert_eq!(leaks[0].para_idx, Some(3));
        assert!(leaks[0].message.contains("this phrase leaked"));

        let sub_issues = lint_document(doc, &idx, LintProfile::Submission);
        assert!(
            sub_issues
                .iter()
                .any(|i| i.code == "CITE_NAKED_SUPERSCRIPT")
        );
        assert!(sub_issues.iter().any(|i| i.code == "FMT_SUPERSCRIPT_LEAK"));
    }

    #[test]
    fn acr001_catches_bounce_backs_and_exempts_headings_and_captions() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Greenhouse gas forcing in benchmark models</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Synthetic greenhouse gas (GHG) drivers alter effective forcing (EF), modifying the adaptive loop (AL) and the finite element method (FEM) (Smith, 2021) (Fig. 1) (II).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Under GHG forcing, AL scales while FEM shifts smoothly (2020).</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Effective forcing and greenhouse gas response</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>1. Greenhouse gas response</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 1 Observed greenhouse gases and effective forcing changes.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 2 Changes in adaptive loop and finite element method.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 Summary of greenhouse gas experiments.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Caption"/></w:pPr><w:r><w:t>图1 Greenhouse gas sensitivity.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>These greenhouse gases increase effective forcing across the finite element method.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let gen_issues = lint_document(doc, &idx, LintProfile::General);
        assert!(gen_issues.iter().all(|i| i.code != "ACR001"));

        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document(doc, &idx, prof);
            let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
            assert_eq!(
                acr001.len(),
                3,
                "expected 3 ACR001 bounce-backs in final body para only: {acr001:?}"
            );
            assert!(acr001.iter().all(|i| i.para_idx == Some(9)));
            assert!(acr001.iter().any(|i| i.message.contains("GHG")));
            assert!(acr001.iter().any(|i| i.message.contains("EF")));
            assert!(acr001.iter().any(|i| i.message.contains("FEM")));
        }
    }

    #[test]
    fn acr002_catches_bureaucratic_plurals_and_ignores_math_and_trig() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>We analyze greenhouse gas(es), solver model(s), and forcing trend(s), plus cos(s) and max(s).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Inside math: </w:t></w:r><m:oMath><m:r><m:t>model(s) + cos(s)</m:t></m:r></m:oMath><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert!(
            lint_document(doc, &idx, LintProfile::General)
                .iter()
                .all(|i| i.code != "ACR002")
        );

        let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
        let acr002: Vec<_> = nature_issues
            .iter()
            .filter(|i| i.code == "ACR002")
            .collect();
        assert_eq!(acr002.len(), 3, "{acr002:?}");
        assert!(acr002.iter().all(|i| i.para_idx == Some(0)));
        assert!(acr002.iter().any(|i| i.message.contains("gas(es)")));
        assert!(acr002.iter().any(|i| i.message.contains("model(s)")));
        assert!(acr002.iter().any(|i| i.message.contains("trend(s)")));
    }

    #[test]
    fn sym001_catches_duplicate_plain_and_omml_symbols_and_ignores_units_panels() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>The spectral damping (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) and residual norm (ERNx) measure solver stability.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Later, the damping </w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t> and error norm ERNx change smoothly at 500 (hPa), 100 (km), 10 (yr), 5 (m s−1), f(ψ), panel (a), panel (b), and eq (1).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 1 The damping (ψ) and norm (ERNx) across panels (a)–(h).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Repeating damping (ψ) and norm (</w:t></w:r><m:oMath><m:sSub><m:e><m:r><m:t>ERN</m:t></m:r></m:e><m:sub><m:r><m:t>x</m:t></m:r></m:sub></m:sSub></m:oMath><w:r><w:t>) at 850 (hPa) and panel (c).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert!(
            lint_document(doc, &idx, LintProfile::General)
                .iter()
                .all(|i| i.code != "SYM001")
        );

        let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
        let sym001: Vec<_> = nature_issues
            .iter()
            .filter(|i| i.code == "SYM001")
            .collect();
        assert_eq!(sym001.len(), 2, "{sym001:?}");
        assert!(sym001.iter().all(|i| i.para_idx == Some(3)));
        assert!(sym001.iter().any(|i| i.message.contains("damping (ψ)")));
        assert!(sym001.iter().any(|i| i.message.contains("norm (ERNx)")));
    }

    #[test]
    fn academic_nomenclature_1500_paragraphs_stays_clean() {
        let mut doc = String::from(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        );
        doc.push_str(
            r#"<w:p><w:r><w:t>Effective forcing (EF) and damping ratio (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) are diagnosed.</w:t></w:r></w:p>"#,
        );
        for i in 1..1500 {
            doc.push_str(&format!(
                r#"<w:p><w:r><w:t>In simulation {i}, EF drives changes in damping ratio ψ without bounce-backs.</w:t></w:r></w:p>"#
            ));
        }
        doc.push_str("</w:body></w:document>");
        let idx = DocumentIndex::parse(&doc).unwrap();
        let issues = lint_document(&doc, &idx, LintProfile::Nature);
        assert!(
            issues
                .iter()
                .all(|i| !matches!(i.code.as_str(), "ACR001" | "ACR002" | "SYM001")),
            "{issues:?}"
        );
    }

    #[test]
    fn fmt_stray_outline_lvl_and_fmt_hidden_all_caps() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>1. Methods in kg and m/s</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>Panel (a) wind speed 10 m/s and Td 280 K, plus 5 kg and s-1.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="9"/></w:pPr><w:r><w:rPr><w:caps w:val="0"/></w:rPr><w:t>Clean override (b) 4 m/s.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let general_issues =
            lint_document_with_styles(doc, Some(styles), &idx, LintProfile::General);
        assert!(general_issues.iter().all(|i| !matches!(
            i.code.as_str(),
            "FMT_STRAY_OUTLINE_LVL" | "FMT_HIDDEN_ALL_CAPS"
        )));

        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document_with_styles(doc, Some(styles), &idx, prof);
            let stray: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
                .collect();
            let caps: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "FMT_HIDDEN_ALL_CAPS")
                .collect();
            assert_eq!(stray.len(), 1, "{stray:?}");
            assert_eq!(stray[0].para_idx, Some(1));
            assert_eq!(caps.len(), 1, "{caps:?}");
            assert_eq!(caps[0].para_idx, Some(1));
        }
    }

    #[test]
    fn num_font_desync_and_duplicate_heading_rules() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:b/><w:color w:val="000000"/><w:sz w:val="28"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let numbering = concat!(
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Calibri"/><w:color w:val="FF0000"/><w:sz w:val="24"/></w:rPr></w:lvl></w:abstractNum>"#,
            r#"<w:abstractNum w:abstractNumId="2"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:color w:val="000000"/><w:sz w:val="28"/></w:rPr></w:lvl></w:abstractNum>"#,
            r#"<w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>"#,
            r#"<w:num w:numId="2"><w:abstractNumId w:val="2"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride></w:num>"#,
            r#"</w:numbering>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>1. First section</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>1. Reset section</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document_with_numbering(
            doc,
            Some(styles),
            Some(numbering),
            &idx,
            LintProfile::Nature,
        );
        let desync: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "NUM_FONT_DESYNC")
            .collect();
        let dup: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "NUM_DUPLICATE_HEADING")
            .collect();
        assert_eq!(desync.len(), 1, "{desync:?}");
        assert_eq!(desync[0].para_idx, Some(0));
        assert_eq!(dup.len(), 1, "{dup:?}");
        assert_eq!(dup[0].para_idx, Some(1));

        // After syncing numId=1 lvl 0 and using consistent numId=1 on both headings, both rules clear.
        let (synced_nxml, _) = crate::numbering::sync_heading_numbering_fonts(
            doc,
            numbering,
            Some(styles),
            &[0],
            Some("Heading1"),
            &crate::format::TextFormatSpec {
                font: Some("Times New Roman".to_string()),
                size_pt: Some(14.0),
                color: Some("000000".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let clean_doc = doc.replace(r#"<w:numId w:val="2"/>"#, r#"<w:numId w:val="1"/>"#);
        let clean_idx = DocumentIndex::parse(&clean_doc).unwrap();
        let clean_issues = lint_document_with_numbering(
            &clean_doc,
            Some(styles),
            Some(&synced_nxml),
            &clean_idx,
            LintProfile::Nature,
        );
        assert!(
            clean_issues
                .iter()
                .all(|i| !matches!(i.code.as_str(), "NUM_FONT_DESYNC" | "NUM_DUPLICATE_HEADING")),
            "{clean_issues:?}"
        );
    }

    #[test]
    fn cjk_bib_snap_to_grid_and_linenum_suppressed() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/></w:style>"#,
            r#"<w:style w:type="table" w:styleId="TableNormal"><w:name w:val="Normal Table"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[1] Reference entry without snapToGrid=0.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[2] Zotero bib entry.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableNormal"/><w:tblBorders><w:top w:val="none"/><w:bottom w:val="none"/></w:tblBorders></w:tblPr><w:tr><w:tc><w:p><w:r><w:t>Cell 1</w:t></w:r></w:p><w:p><w:r><w:t>Cell 2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:drawing><wp:anchor><wp:positionH relativeFrom="margin"><wp:posOffset>-360000</wp:posOffset></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV></wp:anchor></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr><w:lnNumType w:countBy="1" w:restart="continuous"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Nature);

        let cjk: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "CJK_LAYOUT_DRIFT")
            .collect();
        let lay: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "LAY_LINENUM_SUPPRESSED")
            .collect();
        assert_eq!(cjk.len(), 2, "{cjk:?}");
        assert_eq!(lay.len(), 2, "{lay:?}");

        // Clean counterpart with snapToGrid=0 on Bibliography style + Zotero bib para, and bordered table + positive offset.
        let clean_styles = styles.replace(
            r#"<w:name w:val="Bibliography"/></w:style>"#,
            r#"<w:name w:val="Bibliography"/><w:pPr><w:snapToGrid w:val="0"/></w:pPr></w:style>"#,
        );
        let clean_doc = doc
            .replace(
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/>"#,
                r#"<w:p><w:pPr><w:snapToGrid w:val="0"/></w:pPr><w:r><w:fldChar w:fldCharType="begin"/>"#,
            )
            .replace(
                r#"<w:top w:val="none"/><w:bottom w:val="none"/>"#,
                r#"<w:top w:val="single"/><w:bottom w:val="single"/>"#,
            )
            .replace("<wp:posOffset>-360000</wp:posOffset>", "<wp:posOffset>360000</wp:posOffset>");
        let clean_idx = DocumentIndex::parse(&clean_doc).unwrap();
        let clean_issues = lint_document_with_styles(
            &clean_doc,
            Some(&clean_styles),
            &clean_idx,
            LintProfile::Nature,
        );
        assert!(
            clean_issues.iter().all(|i| !matches!(
                i.code.as_str(),
                "CJK_LAYOUT_DRIFT" | "LAY_LINENUM_SUPPRESSED"
            )),
            "{clean_issues:?}"
        );
    }

    #[test]
    fn word_for_windows_refusal_triggers_are_flagged_and_clean_counterparts_pass() {
        // 1. Trigger (c) via lint_document: nested <w:sdt> inside <w:sdtContent>
        let nested_sdt_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:sdt><w:sdtPr><w:id w:val="1"/></w:sdtPr><w:sdtContent>"#,
            r#"<w:p><w:sdt><w:sdtPr><w:id w:val="2"/></w:sdtPr><w:sdtContent><w:r><w:t>Inner</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
            r#"</w:sdtContent></w:sdt>"#,
            r#"</w:body></w:document>"#,
        );
        let nested_idx = DocumentIndex::parse(nested_sdt_doc).unwrap();
        let doc_issues = lint_document(nested_sdt_doc, &nested_idx, LintProfile::General);
        let sdt_hits: Vec<_> = doc_issues
            .iter()
            .filter(|i| i.code == "WIN_NESTED_SDT")
            .collect();
        assert_eq!(sdt_hits.len(), 1, "{doc_issues:?}");
        assert_eq!(sdt_hits[0].severity, LintSeverity::Error);
        assert_eq!(sdt_hits[0].para_idx, Some(0));

        // Sibling (non-nested) <w:sdt> elements must not trigger WIN_NESTED_SDT.
        let sibling_sdt_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:sdt><w:sdtPr><w:id w:val="1"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>First</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
            r#"<w:sdt><w:sdtPr><w:id w:val="2"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Second</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
            r#"</w:body></w:document>"#,
        );
        let sibling_idx = DocumentIndex::parse(sibling_sdt_doc).unwrap();
        assert!(
            lint_document(sibling_sdt_doc, &sibling_idx, LintProfile::General)
                .iter()
                .all(|i| i.code != "WIN_NESTED_SDT")
        );

        // 2. Trigger (a), (b), and (c) via lint_word_windows_refusal_parts
        let doc_with_endnote_pr = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:endnotePr><w:numFmt w:val="lowerRoman"/></w:endnotePr></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let settings_with_fn_pr = concat!(
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnotePr><w:numFmt w:val="decimal"/></w:footnotePr>"#,
            r#"</w:settings>"#,
        );
        let custom_mark_final = concat!(
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" "#,
            r#"xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="_MarkAsFinal"><vt:bool>true</vt:bool></property>"#,
            r#"</Properties>"#,
        );
        let numbering_two_pic_bullets = concat!(
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:numPicBullet w:numPicBulletId="0"/><w:numPicBullet w:numPicBulletId="1"/>"#,
            r#"</w:numbering>"#,
        );
        let header_nested_sdt = concat!(
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p><w:r><w:t>H</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt>"#,
            r#"</w:hdr>"#,
        );
        let parts_missing_notes = vec![
            "word/document.xml".to_string(),
            "word/settings.xml".to_string(),
            "word/numbering.xml".to_string(),
            "docProps/custom.xml".to_string(),
            "word/header1.xml".to_string(),
        ];

        let triggers = lint_word_windows_refusal_parts(
            &parts_missing_notes,
            doc_with_endnote_pr,
            Some(settings_with_fn_pr),
            Some(numbering_two_pic_bullets),
            Some(custom_mark_final),
            &[("word/header1.xml", header_nested_sdt)],
            true,
        );
        assert_eq!(
            triggers
                .iter()
                .filter(|i| i.code == "WIN_MISSING_NOTES_PART")
                .count(),
            2,
            "{triggers:?}"
        );
        assert_eq!(
            triggers
                .iter()
                .filter(|i| i.code == "WIN_MARK_FINAL_PIC_BULLET")
                .count(),
            1,
            "{triggers:?}"
        );
        assert_eq!(
            triggers
                .iter()
                .filter(|i| i.code == "WIN_NESTED_SDT")
                .count(),
            1,
            "{triggers:?}"
        );

        // Clean counterparts: notes parts present, only 1 numPicBullet, _MarkAsFinal=false, no nested SDT.
        let mut parts_with_notes = parts_missing_notes;
        parts_with_notes.push("word/footnotes.xml".to_string());
        parts_with_notes.push("word/endnotes.xml".to_string());
        let numbering_one_pic_bullet = concat!(
            r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:numPicBullet w:numPicBulletId="0"/>"#,
            r#"</w:numbering>"#,
        );
        let clean = lint_word_windows_refusal_parts(
            &parts_with_notes,
            doc_with_endnote_pr,
            Some(settings_with_fn_pr),
            Some(numbering_one_pic_bullet),
            Some(custom_mark_final),
            &[],
            true,
        );
        assert!(clean.is_empty(), "{clean:?}");

        let custom_not_final = custom_mark_final.replace(">true<", ">false<");
        let clean_not_final = lint_word_windows_refusal_parts(
            &parts_with_notes,
            doc_with_endnote_pr,
            Some(settings_with_fn_pr),
            Some(numbering_two_pic_bullets),
            Some(&custom_not_final),
            &[],
            true,
        );
        assert!(clean_not_final.is_empty(), "{clean_not_final:?}");
    }

    #[test]
    fn acr001_skips_references_headings_and_resets_at_appendix_or_supplementary() {
        for (ref_heading, reset_heading) in [
            ("References", "Appendix"),
            ("Reference", "Appendix A"),
            ("Bibliography", "Supplementary Information"),
            ("Works Cited", "Extended Data"),
            ("Literature Cited", "Methods"),
            ("参考文献", "附录"),
        ] {
            let doc = format!(
                concat!(
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:t>Global Circulation (GC) responds to thermal forcing.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:t>{ref_heading}</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Smith, A. et al. Global Circulation changes in Synthetic Benchmark Models (SBM). Journal of Examples 12, 34–45 (2020).</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>1. Jones, B. Global Circulation diagnostics without period</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>2. Lee, C. More Global Circulation notes in Journal of Examples (2021).</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:t>{reset_heading}</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>In this section, Synthetic Benchmark Models and Global Circulation are compared.</w:t></w:r></w:p>"#,
                    r#"</w:body></w:document>"#,
                ),
                ref_heading = ref_heading,
                reset_heading = reset_heading,
            );
            let idx = DocumentIndex::parse(&doc).unwrap();
            let issues = lint_document(&doc, &idx, LintProfile::Nature);
            let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
            assert_eq!(
                acr001.len(),
                1,
                "heading pair ({ref_heading} -> {reset_heading}) should flag only post-reset body GC bounce-back (not refs or spurious SBM decl): {acr001:?}"
            );
            assert_eq!(acr001[0].para_idx, Some(6));
            assert!(acr001[0].message.contains("GC"));
        }

        // Plain Normal-style References heading followed by plain Normal-style Supplementary Information reset.
        let plain_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Global Circulation (GC) is evaluated across runs.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>References</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Smith, A. Global Circulation dynamics in Reference Test Suite (RTS). Journal of Examples (2020).</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Information</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Here Reference Test Suite and Global Circulation are analyzed.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let plain_idx = DocumentIndex::parse(plain_doc).unwrap();
        let plain_acr: Vec<_> = lint_document(plain_doc, &plain_idx, LintProfile::Academic)
            .into_iter()
            .filter(|i| i.code == "ACR001")
            .collect();
        assert_eq!(plain_acr.len(), 1, "{plain_acr:?}");
        assert_eq!(plain_acr[0].para_idx, Some(4));
        assert!(plain_acr[0].message.contains("GC"));

        // A table header cell labeled "References" must not poison later body paragraphs.
        let table_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Global Circulation (GC) is compared across datasets.</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Dataset</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>References</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>After the table, Global Circulation weakens steadily.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let table_idx = DocumentIndex::parse(table_doc).unwrap();
        let table_acr: Vec<_> = lint_document(table_doc, &table_idx, LintProfile::Nature)
            .into_iter()
            .filter(|i| i.code == "ACR001")
            .collect();
        assert_eq!(table_acr.len(), 1, "{table_acr:?}");
        assert_eq!(table_acr[0].para_idx, Some(3));
    }

    #[test]
    fn acr001_skips_bib_fields_bib_styles_and_standalone_numbered_entries() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomRef"><w:name w:val="Zotero Bibliography"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="RefChild"><w:name w:val="Custom Entry"/><w:basedOn w:val="CustomRef"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Global Circulation (GC) drives regional transport.</w:t></w:r></w:p>"#,
            // Multi-paragraph ZOTERO_BIBL field (p1..=p2)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Smith, A. Global Circulation variability in Coupled Model Grid (CMG). Journal of Examples 10, 1–8 (2020).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Jones, B. Global Circulation trends. Journal of Examples 11, 9–14 (2021).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // EndNote EN.REFLIST field (p3)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Lee, C. Global Circulation response (2022).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // NoteExpress bibliography fields (p4, p5)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN NE.Bib </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Chen, D. Global Circulation diagnostics (2023).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:fldSimple w:instr=" ADDIN NoteExpressBib "><w:r><w:t>Wang, F. Global Circulation synthesis (2024).</w:t></w:r></w:fldSimple></w:p>"#,
            // Bibliography-styled paragraph via basedOn inheritance (p6)
            r#"<w:p><w:pPr><w:pStyle w:val="RefChild"/></w:pPr><w:r><w:t>Brown, E. Global Circulation atlas. Journal of Examples (2019).</w:t></w:r></w:p>"#,
            // Standalone numbered and bracketed reference entries without heading/style/field (p7, p8)
            r#"<w:p><w:r><w:t>1. Smith, A. et al. Global Circulation sensitivity in Boundary Layer Scheme (BLS). Journal of Examples 14, 22–35 (2020).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[1] Smith, A. Global Circulation benchmarks in Journal of Examples.</w:t></w:r></w:p>"#,
            // Ordinary numbered prose item MUST still be checked (p9)
            r#"<w:p><w:r><w:t>1. Global Circulation weakens while Coupled Model Grid and Boundary Layer Scheme remain steady.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Nature);
        let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
        assert_eq!(
            acr001.len(),
            1,
            "only ordinary numbered body para p9 should emit ACR001 for GC (and neither CMG nor BLS should leak): {acr001:?}"
        );
        assert_eq!(acr001[0].para_idx, Some(9));
        assert!(acr001[0].message.contains("GC"));
    }

    #[test]
    fn acr001_skips_standalone_captions_in_normal_style_and_flags_body_after_captions() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Global Circulation (GC) is tracked across experiments.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Fig. 1</w:t></w:r><w:r><w:t xml:space="preserve"> | Global Circulation trends in Synthetic Case Study (SCS).</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Fig. 2. Global Circulation profiles across seasons.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Figure 3: Global Circulation sensitivity across latitudes.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Extended Data Fig. 2 | Global Circulation anomalies.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Extended Data Figure 3 – Global Circulation diagnostics.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Fig. 1 | Global Circulation variance.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Figure S2: Global Circulation robustness.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Table 1 | Summary of Global Circulation simulations.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Extended Data Table 1. Global Circulation parameters.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Table 2 — Global Circulation list.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>图1 Global Circulation 模拟变化。</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>表1 Global Circulation 参数表。</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>附图1：Global Circulation 补充图。</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>附表1 - Global Circulation 补充表。</w:t></w:r></w:p>"#,
            // Real body bounce-back after captions (p15) and body prose starting with `Fig. 1 shows...` (p16)
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>After the captions, Global Circulation and Synthetic Case Study appear in body text.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Fig. 1 shows that Global Circulation weakens under forcing.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document(doc, &idx, LintProfile::Nature);
        let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
        assert_eq!(
            acr001.len(),
            2,
            "expected ACR001 only in body paragraphs p15 and p16 (and no spurious SCS decl from Fig. 1): {acr001:?}"
        );
        let paras: Vec<Option<usize>> = acr001.iter().map(|i| i.para_idx).collect();
        assert_eq!(paras, vec![Some(15), Some(16)]);
        assert!(acr001.iter().all(|i| i.message.contains("GC")));
    }

    #[test]
    fn font_platform_drift_skips_whitespace_only_runs_and_keeps_visible_drift() {
        let ws_only_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><w:t>Portable prose</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="PingFang SC"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Aptos" w:eastAsia="微软雅黑"/></w:rPr><w:t xml:space="preserve">   </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:tab/></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><w:t>continues cleanly.</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let rep_ws = audit_document_fonts(ws_only_doc, None);
        assert!(
            rep_ws.portable_only && rep_ws.drift_warnings.is_empty(),
            "whitespace-only runs should not trigger FONT_PLATFORM_DRIFT: {rep_ws:?}"
        );
        let idx_ws = DocumentIndex::parse(ws_only_doc).unwrap();
        let lint_ws = lint_document(ws_only_doc, &idx_ws, LintProfile::Nature);
        assert!(
            lint_ws.iter().all(|i| i.code != "FONT_PLATFORM_DRIFT"),
            "unexpected FONT_PLATFORM_DRIFT on whitespace-only runs: {lint_ws:?}"
        );

        // Visible text run carrying an OS-specific font alongside leading space still triggers drift.
        let visible_drift_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Aptos"/></w:rPr><w:t xml:space="preserve"> visible</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let rep_vis = audit_document_fonts(visible_drift_doc, None);
        assert!(!rep_vis.portable_only);
        assert_eq!(rep_vis.drift_warnings.len(), 1, "{rep_vis:?}");
        assert!(rep_vis.drift_warnings[0].message.contains("Aptos"));
        assert!(!rep_vis.drift_warnings[0].message.contains("Calibri"));

        // Textbox <w:pPr> and <m:oMath> font drift inside an outer drawing <w:r> must still be caught,
        // while whitespace-only runs inside the textbox stay ignored.
        let textbox_drift_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:drawing><wps:txbx><w:txbxContent>"#,
            r#"<w:p>"#,
            r#"<w:pPr><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:pPr>"#,
            r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Aptos"/></w:rPr><m:t>x</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Segoe UI"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>"#,
            r#"</w:p>"#,
            r#"</w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let rep_tb = audit_document_fonts(textbox_drift_doc, None);
        assert!(!rep_tb.portable_only, "{rep_tb:?}");
        assert!(
            rep_tb
                .drift_warnings
                .iter()
                .any(|w| w.message.contains("Calibri") && w.para_idx == Some(1)),
            "expected textbox pPr Calibri drift at p1: {rep_tb:?}"
        );
        assert!(
            rep_tb
                .drift_warnings
                .iter()
                .any(|w| w.message.contains("Aptos") && w.para_idx == Some(1)),
            "expected textbox oMath Aptos drift at p1: {rep_tb:?}"
        );
        assert!(
            rep_tb
                .drift_warnings
                .iter()
                .all(|w| !w.message.contains("Segoe UI")),
            "whitespace-only textbox run should stay ignored: {rep_tb:?}"
        );
    }

    #[test]
    fn multi_section_page_numbering_continuity_and_link_audit() {
        // 1. Clean front-matter: Cover (no header/footer) -> Roman front-matter -> Arabic body start=1 -> Landscape continuation.
        let clean_frontmatter = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Title Page</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Chapter 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Wide Table Appendix</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:footerReference w:type="default" r:id="rId3"/><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgNumType w:fmt="decimal"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let clean_idx = DocumentIndex::parse(clean_frontmatter).unwrap();
        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document(clean_frontmatter, &clean_idx, prof);
            assert!(
                issues.iter().all(|i| !matches!(
                    i.code.as_str(),
                    "PAG_RESTART_CONTINUITY" | "PAG_SECTION_LINK"
                )),
                "unexpected pagination continuity issue in {prof:?}: {issues:?}"
            );
        }

        // 1b. Clean Cover with titlePg + first-only header -> Arabic body start=1.
        let clean_cover_title_pg = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="first" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:titlePg/></w:sectPr></w:pPr><w:r><w:t>Cover</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Main Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_cover = DocumentIndex::parse(clean_cover_title_pg).unwrap();
        let issues_cover = lint_document(clean_cover_title_pg, &idx_cover, LintProfile::Nature);
        assert!(
            issues_cover.iter().all(|i| !matches!(
                i.code.as_str(),
                "PAG_RESTART_CONTINUITY" | "PAG_SECTION_LINK"
            )),
            "{issues_cover:?}"
        );

        // 2. Broken mid-body Arabic restart (w:start="1" in Chapter 2 after numbered Chapter 1).
        let mid_body_restart = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Chapter 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Chapter 2</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Chapter 3</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:footerReference w:type="default" r:id="rId3"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_mid = DocumentIndex::parse(mid_body_restart).unwrap();
        assert!(
            lint_document(mid_body_restart, &idx_mid, LintProfile::General)
                .iter()
                .all(|i| !matches!(
                    i.code.as_str(),
                    "PAG_RESTART_CONTINUITY" | "PAG_SECTION_LINK"
                ))
        );
        let mid_issues: Vec<_> = lint_document(mid_body_restart, &idx_mid, LintProfile::Academic)
            .into_iter()
            .filter(|i| i.code == "PAG_RESTART_CONTINUITY")
            .collect();
        assert_eq!(mid_issues.len(), 1, "{mid_issues:?}");
        assert_eq!(mid_issues[0].para_idx, Some(1));

        // 3. Roman -> decimal without w:start="1".
        let roman_missing_start = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Front Matter</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_rms = DocumentIndex::parse(roman_missing_start).unwrap();
        let rms_issues: Vec<_> = lint_document(roman_missing_start, &idx_rms, LintProfile::Nature)
            .into_iter()
            .filter(|i| i.code == "PAG_RESTART_CONTINUITY")
            .collect();
        assert_eq!(rms_issues.len(), 1, "{rms_issues:?}");
        assert!(rms_issues[0].message.contains("without w:start=\"1\""));

        // 4. Roman -> w:start="1" without w:fmt="decimal".
        let roman_missing_fmt = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="upperRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Preface</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:start="1"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_rmf = DocumentIndex::parse(roman_missing_fmt).unwrap();
        let rmf_issues: Vec<_> =
            lint_document(roman_missing_fmt, &idx_rmf, LintProfile::Submission)
                .into_iter()
                .filter(|i| i.code == "PAG_RESTART_CONTINUITY")
                .collect();
        assert_eq!(rmf_issues.len(), 1, "{rmf_issues:?}");
        assert!(rmf_issues[0].message.contains("without w:fmt=\"decimal\""));

        // 5. Suspected unintentional link-to-previous (no header/footer override alongside pgNumType transition or orientation change).
        let unlinked_missing_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Front Matter</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Body Portrait</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Landscape Appendix</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_link = DocumentIndex::parse(unlinked_missing_doc).unwrap();
        let link_issues: Vec<_> =
            lint_document(unlinked_missing_doc, &idx_link, LintProfile::Nature)
                .into_iter()
                .filter(|i| i.code == "PAG_SECTION_LINK")
                .collect();
        assert_eq!(link_issues.len(), 2, "{link_issues:?}");
        assert_eq!(link_issues[0].para_idx, Some(1));
        assert_eq!(link_issues[1].para_idx, None);
    }

    #[test]
    fn stray_outline_lvl_captions_and_toc_pseudo_headings() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0: genuine Heading1 -> clean
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:t>1. Background</w:t></w:r></w:p>"#,
            // p1: Fig. N caption carrying stray outlineLvl -> FMT_STRAY_OUTLINE_LVL
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Fig. 1 | Observed anomalies.</w:t></w:r></w:p>"#,
            // p2: 表N caption carrying stray outlineLvl -> FMT_STRAY_OUTLINE_LVL
            r#"<w:p><w:pPr><w:pStyle w:val="Caption"/><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>表1 模型参数汇总</w:t></w:r></w:p>"#,
            // p3: long body paragraph carrying stray outlineLvl -> FMT_STRAY_OUTLINE_LVL
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Long body paragraph with stray outline level. It describes experimental setup across multiple models and seasons.</w:t></w:r></w:p>"#,
            // p4: short bold Normal pseudo-heading -> FMT_TOC_PSEUDO_HEADING
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1. Introduction</w:t></w:r></w:p>"#,
            // p5: short bold Normal pseudo-heading (sub-level) -> FMT_TOC_PSEUDO_HEADING
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1.1 Methods</w:t></w:r></w:p>"#,
            // p6: short bold Normal pseudo-heading (Chinese chapter) -> FMT_TOC_PSEUDO_HEADING
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>第一章 绪论</w:t></w:r></w:p>"#,
            // p7: non-bold Normal numbered item -> NOT pseudo-heading
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>1. Ordinary numbered sentence.</w:t></w:r></w:p>"#,
            // p8: bold Normal numbered item inside table -> NOT pseudo-heading
            r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1. Table Label</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // p9: bold Normal bibliography entry -> NOT pseudo-heading
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1. Smith, A. et al. Climate dynamics (2020).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let general = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::General);
        assert!(general.iter().all(|i| !matches!(
            i.code.as_str(),
            "FMT_STRAY_OUTLINE_LVL" | "FMT_TOC_PSEUDO_HEADING"
        )));

        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document_with_styles(doc, Some(styles), &idx, prof);
            let stray: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
                .map(|i| i.para_idx)
                .collect();
            assert_eq!(stray, vec![Some(1), Some(2), Some(3)], "{issues:?}");

            let pseudo: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "FMT_TOC_PSEUDO_HEADING")
                .map(|i| i.para_idx)
                .collect();
            assert_eq!(pseudo, vec![Some(4), Some(5), Some(6)], "{issues:?}");
        }
    }

    #[test]
    fn toc_style_drift_audits_tabs_and_os_fonts_only_when_toc_field_present() {
        let styles_drifted = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="微软雅黑"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC2"><w:name w:val="toc 2"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="PingFang SC"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC3"><w:name w:val="toc 3"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );

        // 1. Without a TOC field, TOC_STYLE_DRIFT must NOT fire even when styles_xml defines drifted TOC1/TOC2.
        let doc_no_toc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Body text without a table of contents.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_no_toc = DocumentIndex::parse(doc_no_toc).unwrap();
        let issues_no_toc = lint_document_with_styles(
            doc_no_toc,
            Some(styles_drifted),
            &idx_no_toc,
            LintProfile::Academic,
        );
        assert!(
            issues_no_toc.iter().all(|i| i.code != "TOC_STYLE_DRIFT"),
            "{issues_no_toc:?}"
        );

        // 2. With a TOC field (including inside an SDT container), drifted TOC1 (no dot-leader tab + OS font)
        //    and TOC2 (OS font only) fire TOC_STYLE_DRIFT, while clean TOC3 passes.
        let doc_with_sdt_toc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val="Table of Contents"/></w:docPartObj></w:sdtPr><w:sdtContent>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1. Introduction</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"</w:sdtContent></w:sdt>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_toc = DocumentIndex::parse(doc_with_sdt_toc).unwrap();
        assert!(
            lint_document_with_styles(
                doc_with_sdt_toc,
                Some(styles_drifted),
                &idx_toc,
                LintProfile::General
            )
            .iter()
            .all(|i| i.code != "TOC_STYLE_DRIFT")
        );
        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues =
                lint_document_with_styles(doc_with_sdt_toc, Some(styles_drifted), &idx_toc, prof);
            let toc_issues: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "TOC_STYLE_DRIFT")
                .collect();
            assert_eq!(toc_issues.len(), 2, "{toc_issues:?}");
            assert!(toc_issues.iter().any(|i| i.snippet == "TOC1"
                && i.message.contains("dot-leader")
                && i.message.contains("Calibri")
                && i.message.contains("微软雅黑")));
            assert!(
                toc_issues
                    .iter()
                    .any(|i| i.snippet == "TOC2" && i.message.contains("PingFang SC"))
            );
            assert!(toc_issues.iter().all(|i| i.snippet != "TOC3"));
        }

        // 3. Hardened TOC 1..3 styles produce zero TOC_STYLE_DRIFT warnings.
        let styles_clean = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC2"><w:name w:val="toc 2"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC3"><w:name w:val="toc 3"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let clean_issues = lint_document_with_styles(
            doc_with_sdt_toc,
            Some(styles_clean),
            &idx_toc,
            LintProfile::Nature,
        );
        assert!(
            clean_issues.iter().all(|i| i.code != "TOC_STYLE_DRIFT"),
            "{clean_issues:?}"
        );
    }

    #[test]
    fn field_update_on_open_flags_truthy_update_fields_and_dirty_attrs_in_academic_profiles() {
        let dirty_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:fldSimple w:instr="PAGE" w:dirty="1"><w:r><w:t>1</w:t></w:r></w:fldSimple></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let settings_true = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#;
        let settings_bare = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields/></w:settings>"#;
        let settings_on = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="on"/></w:settings>"#;
        let settings_false = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="false"/></w:settings>"#;

        let idx_dirty = DocumentIndex::parse(dirty_doc).unwrap();
        // Inactive in General profile
        assert!(
            lint_document_with_settings(
                dirty_doc,
                None,
                None,
                Some(settings_true),
                &idx_dirty,
                LintProfile::General
            )
            .iter()
            .all(|i| i.code != "FIELD_UPDATE_ON_OPEN")
        );

        // Active in Academic, Nature, Submission
        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document_with_settings(
                dirty_doc,
                None,
                None,
                Some(settings_true),
                &idx_dirty,
                prof,
            );
            let field_issues: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "FIELD_UPDATE_ON_OPEN")
                .collect();
            assert_eq!(field_issues.len(), 2, "{field_issues:?}");
            assert!(
                field_issues
                    .iter()
                    .all(|i| i.severity == LintSeverity::Warning
                        && i.message.contains("wordx sanitize --clear-update-fields"))
            );
        }

        // Truthy variants in settings.xml
        assert_eq!(
            lint_settings_update_fields(settings_bare, LintProfile::Academic).len(),
            1
        );
        assert_eq!(
            lint_settings_update_fields(settings_on, LintProfile::Nature).len(),
            1
        );
        assert!(lint_settings_update_fields(settings_false, LintProfile::Submission).is_empty());

        // Clean doc (only w:dirty="false" and comment/text mentions) produces zero warnings
        let clean_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="false"/></w:r><w:r><w:t>w:dirty="true"</w:t></w:r></w:p>"#,
            r#"</w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#,
        );
        let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
        let clean_issues = lint_document_with_settings(
            clean_doc,
            None,
            None,
            Some(settings_false),
            &idx_clean,
            LintProfile::Academic,
        );
        assert!(
            clean_issues
                .iter()
                .all(|i| i.code != "FIELD_UPDATE_ON_OPEN")
        );
    }

    #[test]
    fn w005_exempts_bib_fields_bib_styles_and_page_ranges() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="ZoteroBibliography"><w:name w:val="Zotero Bibliography"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography1"><w:name w:val="Bibliography 1"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0..=p1: Multi-paragraph ZOTERO_BIBL field with ASCII page numbers 1999-2049 & 1800-1820
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Smith, A. Journal 12, 1999-2049 (2020).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Jones, B. Archive 4, 1800-1820 (2021).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // p2: EndNoteReflist
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Lee, C. Review 8, 1999-2049 (2022).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // p3: NoteExpressBib
            r#"<w:p><w:fldSimple w:instr=" ADDIN NoteExpressBib "><w:r><w:t>Chen, D. Study 5, 1999-2049 (2023).</w:t></w:r></w:fldSimple></w:p>"#,
            // p4..=p6: Bibliography / ZoteroBibliography / Bibliography1 styled paragraphs
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>Wang, E. Report 3, 1999-2049 (2019).</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="ZoteroBibliography"/></w:pPr><w:r><w:t>Zhou, F. Survey 7, 1999-2049 (2018).</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography1"/></w:pPr><w:r><w:t>Lin, G. Notes 9, 1999-2049 (2017).</w:t></w:r></w:p>"#,
            // p7..=p12: Body prose page-range markers exempt
            r#"<w:p><w:r><w:t>Journal 12: 1999-2049.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>第12期：1999-2049。</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See Smith (2020, p. 1999-2049) for details.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>See Smith (2020, pp. 1999-2049) for details.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Refer to page  1999-2049 in the appendix.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Refer to pages 1999-2049 in the appendix.</w:t></w:r></w:p>"#,
            // p13: Page range first, then genuine prose year range -> MUST still warn on 1990-2020!
            r#"<w:p><w:r><w:t>See pp. 1999-2049 for data spanning 1990-2020.</w:t></w:r></w:p>"#,
            // p14: Classic prose year range -> MUST warn!
            r#"<w:p><w:r><w:t>From 1990-2020 observations increased.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document_with_styles(doc, Some(styles), &idx, prof);
            let w005: Vec<_> = issues.iter().filter(|i| i.code == "W005").collect();
            assert_eq!(w005.len(), 2, "unexpected W005 findings: {w005:?}");
            assert_eq!(w005[0].para_idx, Some(13));
            assert_eq!(w005[0].snippet, "1990-2020");
            assert_eq!(w005[1].para_idx, Some(14));
            assert_eq!(w005[1].snippet, "1990-2020");
        }
    }

    #[test]
    fn cjk_table_fit_text_detects_tc_fit_text_and_run_spacing_scaling() {
        let bad_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl>"#,
            r#"<w:tr>"#,
            // Cell 0 (p0): <w:tcFitText/> with CJK text -> triggers
            r#"<w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/></w:rPr><w:t>指标名称</w:t></w:r></w:p></w:tc>"#,
            // Cell 1 (p1): CJK run with hardcoded w:spacing != 0 and w:w != 100 -> triggers
            r#"<w:tc><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:spacing w:val="-10"/><w:w w:val="85"/></w:rPr><w:t>观测数据</w:t></w:r></w:p></w:tc>"#,
            // Cell 2 (p2): <w:tcFitText/> with Latin-only text -> must NOT trigger
            r#"<w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc>"#,
            // Cell 3 (p3): Latin run with w:spacing="-10" inside table -> must NOT trigger
            r#"<w:tc><w:p><w:r><w:rPr><w:spacing w:val="-10"/><w:w w:val="85"/></w:rPr><w:t>Value</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl>"#,
            // p4: CJK run outside table with w:spacing="-10" -> must NOT trigger CJK_TABLE_FIT_TEXT
            r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:spacing w:val="-10"/></w:rPr><w:t>表外中文正文。</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_bad = DocumentIndex::parse(bad_doc).unwrap();
        assert!(
            lint_document(bad_doc, &idx_bad, LintProfile::General)
                .iter()
                .all(|i| i.code != "CJK_TABLE_FIT_TEXT")
        );

        for prof in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = lint_document(bad_doc, &idx_bad, prof);
            let hits: Vec<_> = issues
                .iter()
                .filter(|i| i.code == "CJK_TABLE_FIT_TEXT")
                .collect();
            assert_eq!(
                hits.len(),
                2,
                "expected 2 CJK_TABLE_FIT_TEXT hits: {hits:?}"
            );
            assert!(hits.iter().all(|i| i.severity == LintSeverity::Warning
                && i.message.contains("wordx table props --fit-text false")
                && i.message.contains("wordx format text --clear-char-spacing")));
            assert!(hits.iter().any(|i| i.para_idx == Some(0)));
            assert!(hits.iter().any(|i| i.para_idx == Some(1)));
        }

        // Clean counterpart: tcFitText disabled (w:val="0" or absent), w:spacing="0", w:w="100".
        let clean_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:tcPr><w:tcFitText w:val="0"/></w:tcPr><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/></w:rPr><w:t>指标名称</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:spacing w:val="0"/><w:w w:val="100"/></w:rPr><w:t>观测数据</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
        let clean_issues = lint_document(clean_doc, &idx_clean, LintProfile::Nature);
        assert!(
            clean_issues.iter().all(|i| i.code != "CJK_TABLE_FIT_TEXT"),
            "{clean_issues:?}"
        );
    }

    #[test]
    fn font_mojibake_detects_all_gbk_garbled_fonts_across_doc_styles_and_font_table() {
        let cases = [
            ("瀹嬩綋", "宋体"),
            ("榛戜綋", "黑体"),
            ("妤蜂綋", "楷体"),
            ("浠垮畫", "仿宋"),
            ("寰蒋闆呴粦", "微软雅黑"),
            ("鍗庢枃涓畫", "华文中宋"),
            ("鍗庢枃瀹嬩綋", "华文宋体"),
            ("鍗庢枃妤蜂綋", "华文楷体"),
            ("鍗庢枃浠垮畫", "华文仿宋"),
            ("绛夌嚎", "等线"),
            ("闅朵功", "隶书"),
            ("骞煎渾", "幼圆"),
            ("鏂板畫浣", "新宋体"),
            ("鏂板畫浣?", "新宋体"),
        ];
        for (garbled, expected) in cases {
            assert_eq!(
                detect_mojibake_font(garbled),
                Some(expected),
                "failed mapping for {garbled}"
            );
        }
        assert_eq!(detect_mojibake_font("宋体"), None);
        assert_eq!(detect_mojibake_font("Times New Roman"), None);

        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="瀹嬩綋" w:eastAsia="瀹嬩綋"/></w:rPr><w:t>第一段</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="瀹嬩綋" w:cs="榛戜綋"/></w:rPr><w:t>第二段</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="鏂板畫浣搱"/></w:rPr><w:t>第三段</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal"><w:rPr><w:rFonts w:eastAsia="瀹嬩綋" w:hAnsi="妤蜂綋"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let ft_xml = concat!(
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:font w:name="Times New Roman"/>"#,
            r#"<w:font w:name="瀹嬩綋"><w:charset w:val="86"/></w:font>"#,
            r#"<w:font w:name="寰蒋闆呴粦"/>"#,
            r#"</w:fonts>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        for prof in [
            LintProfile::General,
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let doc_styles_issues: Vec<_> =
                lint_document_with_styles(doc, Some(styles), &idx, prof)
                    .into_iter()
                    .filter(|i| i.code == "FONT_MOJIBAKE")
                    .collect();
            // 3 distinct garbled fonts in document.xml + 2 distinct garbled fonts in styles.xml = 5
            assert_eq!(
                doc_styles_issues.len(),
                5,
                "expected 5 FONT_MOJIBAKE issues for {prof:?}: {doc_styles_issues:?}"
            );
            assert!(
                doc_styles_issues
                    .iter()
                    .all(|i| i.severity == LintSeverity::Warning)
            );
            // Document "瀹嬩綋" occurs 3 times (ascii + eastAsia in p0, eastAsia in p1)
            assert!(doc_styles_issues.iter().any(|i| {
                i.para_idx == Some(0)
                    && i.message.contains("word/document.xml")
                    && i.message.contains("瀹嬩綋")
                    && i.message.contains("3 occurrence(s)")
                    && i.message.contains("宋体")
                    && i.message
                        .contains(r#"wordx format text <file> --replace-font "瀹嬩綋=宋体""#)
            }));
            // Prefix "鏂板畫浣搱" -> "新宋体"
            assert!(doc_styles_issues.iter().any(|i| {
                i.para_idx == Some(2)
                    && i.message.contains("鏂板畫浣搱")
                    && i.message.contains("新宋体")
            }));
            // Styles "妤蜂綋" -> "楷体"
            assert!(doc_styles_issues.iter().any(|i| {
                i.para_idx.is_none()
                    && i.message.contains("word/styles.xml")
                    && i.message.contains("妤蜂綋")
                    && i.message.contains("楷体")
            }));

            let ft_issues: Vec<_> = lint_font_table_parts(
                Some(ft_xml),
                None,
                doc,
                Some(styles),
                &["word/document.xml".to_string()],
                prof,
            )
            .into_iter()
            .filter(|i| i.code == "FONT_MOJIBAKE")
            .collect();
            assert_eq!(ft_issues.len(), 2, "{ft_issues:?}");
            assert!(ft_issues.iter().any(|i| {
                i.message.contains("word/fontTable.xml")
                    && i.message.contains("瀹嬩綋")
                    && i.message.contains("宋体")
            }));
            assert!(ft_issues.iter().any(|i| {
                i.message.contains("word/fontTable.xml")
                    && i.message.contains("寰蒋闆呴粦")
                    && i.message.contains("微软雅黑")
            }));
        }

        // Clean fonts produce zero FONT_MOJIBAKE issues.
        let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>正常中文</w:t></w:r></w:p></w:body></w:document>"#;
        let clean_ft = r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:font w:name="Times New Roman"/><w:font w:name="宋体"/></w:fonts>"#;
        let clean_idx = DocumentIndex::parse(clean_doc).unwrap();
        assert!(
            lint_document(clean_doc, &clean_idx, LintProfile::Academic)
                .iter()
                .all(|i| i.code != "FONT_MOJIBAKE")
        );
        assert!(
            lint_font_table_parts(
                Some(clean_ft),
                None,
                clean_doc,
                None,
                &[],
                LintProfile::Academic
            )
            .iter()
            .all(|i| i.code != "FONT_MOJIBAKE")
        );
    }

    #[test]
    fn w001_ignores_nbsp_and_flags_ascii_xml_whitespace() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            "<w:p><w:r><w:t>\u{00A0}</w:t></w:r><w:r><w:t>alpha\u{00A0}</w:t></w:r></w:p>",
            r#"<w:p><w:r><w:t> leading</w:t></w:r><w:r><w:t>trailing </w:t></w:r></w:p>"#,
            "<w:p><w:r><w:t>\t</w:t></w:r></w:p>",
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let w001: Vec<_> = lint_document(doc, &idx, LintProfile::General)
            .into_iter()
            .filter(|i| i.code == "W001")
            .collect();
        assert_eq!(w001.len(), 3, "{w001:?}");
        assert!(w001.iter().all(|i| i.para_idx != Some(0)));
        assert_eq!(
            w001.iter().filter(|i| i.para_idx == Some(1)).count(),
            2,
            "{w001:?}"
        );
        assert_eq!(
            w001.iter().filter(|i| i.para_idx == Some(2)).count(),
            1,
            "{w001:?}"
        );
    }

    #[test]
    fn fmt_stray_outline_lvl_exempts_numbered_normal_headings() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0: Normal-styled numbered heading -> exempt
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>4.1 Regional Analysis</w:t></w:r></w:p>"#,
            // p1: Normal-styled Chinese chapter heading -> exempt
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>第一章 绪论</w:t></w:r></w:p>"#,
            // p2: prose with stray outlineLvl -> flagged
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>4.1 Regional analysis shows significant changes across simulations.</w:t></w:r></w:p>"#,
            // p3: caption with stray outlineLvl -> flagged
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Fig. 2 | Regional anomalies.</w:t></w:r></w:p>"#,
            // p4: empty para with stray outlineLvl -> flagged
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr></w:p>"#,
            // p5: numbered heading text inside table -> flagged
            r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>4.1 Regional Analysis</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // p6: list fragment with stray outlineLvl -> flagged
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(1) First sub-item</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);
        let stray: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
            .map(|i| i.para_idx)
            .collect();
        assert_eq!(
            stray,
            vec![Some(2), Some(3), Some(4), Some(5), Some(6)],
            "{issues:?}"
        );
    }

    #[test]
    fn fmt_stray_outline_lvl_exempts_cjk_numbered_headings() {
        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0..p6: CJK Chinese numeral & fullwidth-dot / ideographic-comma headings -> exempt
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>一、研究背景与意义</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>（一）区域气候特征</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(二) 试验设计与方法</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1．引言</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1.1． 数据来源与预处理</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1．2 模型对比分析</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1、主要结论</w:t></w:r></w:p>"#,
            // p7..p9: sentence ending in 。, Arabic list item, and table caption -> still flagged
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>一、上述方法在多个模式中均适用。</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(1) 列表子项说明</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>表1 试验参数设置</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);
        let stray: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
            .map(|i| i.para_idx)
            .collect();
        assert_eq!(stray, vec![Some(7), Some(8), Some(9)], "{issues:?}");
    }

    #[test]
    fn acr001_exempts_keywords_paragraphs() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Synthetic Hadley circulation (HC) and sea surface temperature (SST) variability.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Keywords: Hadley circulation; sea surface temperature</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>  KEY WORDS：Hadley circulation; sea surface temperature</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Keyword: Hadley circulation</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>关键词：Hadley circulation；sea surface temperature</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>关键字: Hadley circulation</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>關鍵詞：Hadley circulation；sea surface temperature</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Index Terms: Hadley circulation, sea surface temperature</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Keywords are related to Hadley circulation in this sentence.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let acr001: Vec<_> = lint_document(doc, &idx, LintProfile::Academic)
            .into_iter()
            .filter(|i| i.code == "ACR001")
            .collect();
        assert_eq!(acr001.len(), 1, "{acr001:?}");
        assert_eq!(acr001[0].para_idx, Some(8));
        assert!(is_keywords_para("關鍵詞：氣候變化"));
        assert!(is_keywords_para("關鍵字: 氣候變化"));
        assert!(is_keywords_para("Index Terms: Climate diagnostics"));
        assert!(!is_keywords_para("Index Terms are listed below."));
    }

    #[test]
    fn flags_legacy_compatibility_mode_and_degraded_quote_fields() {
        let doc_with_omml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Eq:</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_omml = DocumentIndex::parse(doc_with_omml).unwrap();

        let settings_11 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/></w:compat></w:settings>"#;
        let settings_12 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/></w:compat></w:settings>"#;
        let settings_15 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#;

        let i11 = lint_document_with_settings(
            doc_with_omml,
            None,
            None,
            Some(settings_11),
            &idx_omml,
            LintProfile::General,
        );
        assert!(i11.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

        let i12 = lint_document_with_settings(
            doc_with_omml,
            None,
            None,
            Some(settings_12),
            &idx_omml,
            LintProfile::Academic,
        );
        assert!(i12.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

        let i15 = lint_document_with_settings(
            doc_with_omml,
            None,
            None,
            Some(settings_15),
            &idx_omml,
            LintProfile::Academic,
        );
        assert!(!i15.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

        // Legacy mode without equations should NOT emit COMPAT_LEGACY_MODE
        let doc_no_eq = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Plain prose.</w:t></w:r></w:p></w:body></w:document>"#;
        let idx_no_eq = DocumentIndex::parse(doc_no_eq).unwrap();
        let i_plain = lint_document_with_settings(
            doc_no_eq,
            None,
            None,
            Some(settings_11),
            &idx_no_eq,
            LintProfile::Academic,
        );
        assert!(!i_plain.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

        // Degraded QUOTE equationxml field (complex field + fldSimple)
        let doc_quote = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> QUOTE "equationxml" \* MERGEFORMAT </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[eq]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:fldSimple w:instr=" QUOTE &quot;hello&quot; "><w:r><w:t>hello</w:t></w:r></w:fldSimple></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_quote = DocumentIndex::parse(doc_quote).unwrap();
        let iq = lint_document_with_settings(
            doc_quote,
            None,
            None,
            Some(settings_15),
            &idx_quote,
            LintProfile::General,
        );
        let degraded: Vec<_> = iq
            .iter()
            .filter(|i| i.code == "OMML_DEGRADED_QUOTE")
            .collect();
        assert_eq!(degraded.len(), 1, "{iq:?}");
        assert_eq!(degraded[0].para_idx, Some(0));
    }

    #[test]
    fn consolidated_lint_scan_and_styles_cache_match_standalone_parsers_across_all_profiles() {
        let styles_xml = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:docDefaults>"#,
            r#"<w:rPrDefault><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun"/><w:sz w:val="24"/></w:rPr></w:rPrDefault>"#,
            r#"<w:pPrDefault><w:pPr><w:widowControl/></w:pPr></w:pPrDefault>"#,
            r#"</w:docDefaults>"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal" w:default="1"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:sz w:val="32"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="20"/></w:rPr></w:style>"#,
            r#"<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/><w:bottom w:val="single" w:sz="4"/></w:tblBorders></w:tblPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="MojibakeStyle"><w:name w:val="Mojibake"/><w:rPr><w:rFonts w:eastAsia="ËÎÌå"/></w:rPr></w:style>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:style w:type="paragraph" w:styleId="ChoiceStyle"><w:name w:val="Choice"/></w:style></mc:Choice><mc:Fallback><w:style w:type="paragraph" w:styleId="FallbackDecoy"><w:name w:val="FallbackDecoy"/><w:rPr><w:rFonts w:ascii="DecoyFallbackFont"/></w:rPr></w:style></mc:Fallback></mc:AlternateContent>"#,
            r#"</w:styles>"#,
        );

        let doc_xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            // p0: Heading1 with pPrChange decoy
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:pPrChange w:id="1" w:author="A"><w:pPr><w:pageBreakBefore/><w:keepNext w:val="0"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
            // p1: W001 spacing + visible OS-specific font + empty-run decoy font + rPrChange decoy + mojibake font + mc:Fallback decoys
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="ËÎÌå"/><w:rPrChange w:id="2" w:author="A"><w:rPr><w:rFonts w:ascii="OldTrackedFont"/></w:rPr></w:rPrChange></w:rPr><w:t>Hello</w:t></w:r><w:r><w:rPr><w:rFonts w:ascii="EmptyRunOnlyFont"/></w:rPr></w:r><w:r><w:t>world</w:t></w:r><mc:AlternateContent><mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="FallbackOnlyFont"/><w:vertAlign w:val="superscript"/></w:rPr><w:fldChar w:fldCharType="begin" w:dirty="true"/><w:t>99</w:t></w:r><w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p><w:r><w:t>fallback sdt</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt></mc:Fallback></mc:AlternateContent></w:p>"#,
            // p2: dirty fldChar and fldSimple + superscripts (naked citation + leak + balanced field)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText> REF _Ref1 </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:fldSimple w:instr=" PAGE " w:dirty="1"><w:r><w:t>1</w:t></w:r></w:fldSimple><w:r><w:t>See prior work</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t> and also</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3 and</w:t></w:r></w:p>"#,
            // p3: nested w:sdt
            r#"<w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p><w:r><w:t>Nested SDT body</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt>"#,
            // p4: paragraph-level sectPr (section break 1) with sectPrChange decoy
            r#"<w:p><w:pPr><w:keepLines/><w:sectPr><w:pgNumType w:start="1"/><w:sectPrChange w:id="3" w:author="A"><w:sectPr><w:pgNumType w:start="9"/></w:sectPr></w:sectPrChange></w:sectPr></w:pPr><w:r><w:t>Section break paragraph</w:t></w:r></w:p>"#,
            // Table using TableGrid style
            r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/></w:tblPr><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // Body-level sectPr with docGrid, footnotePr, endnotePr, and restarted page numbering
            r#"<w:sectPr><w:pgNumType w:start="1"/><w:docGrid w:type="lines" w:linePitch="312"/><w:footnotePr><w:numFmt w:val="decimal"/></w:footnotePr><w:endnotePr><w:numFmt w:val="lowerRoman"/></w:endnotePr></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );

        let font_table_xml = r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:font w:name="Times New Roman"/></w:fonts>"#;
        let settings_xml = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#;
        let pkg_parts = vec![
            "word/document.xml".to_string(),
            "word/styles.xml".to_string(),
            "word/settings.xml".to_string(),
            "word/fontTable.xml".to_string(),
        ];

        let idx = DocumentIndex::parse(doc_xml).unwrap();
        let styles_cache = StylesLintCache::parse(Some(styles_xml));

        // 1. Verify StylesLintCache matches every standalone styles parser.
        let standalone_pag = parse_styles_pagination_info(styles_xml);
        assert_eq!(
            styles_cache.pagination.default_keep_next,
            standalone_pag.default_keep_next
        );
        assert_eq!(
            styles_cache.pagination.default_widow_control,
            standalone_pag.default_widow_control
        );
        assert_eq!(
            styles_cache.pagination.styles.len(),
            standalone_pag.styles.len()
        );
        for (id, node) in &standalone_pag.styles {
            let cached = styles_cache
                .pagination
                .styles
                .get(id)
                .expect("cached pagination style should exist");
            assert_eq!(cached.name, node.name);
            assert_eq!(cached.based_on, node.based_on);
            assert_eq!(cached.outline_lvl, node.outline_lvl);
            assert_eq!(cached.keep_next, node.keep_next);
            assert_eq!(cached.widow_control, node.widow_control);
        }
        assert_eq!(
            styles_cache.bordered_table_styles,
            parse_bordered_table_styles(styles_xml)
        );
        let standalone_toc = parse_toc_styles_catalog(styles_xml);
        assert_eq!(
            styles_cache.toc_catalog.default_ascii,
            standalone_toc.default_ascii
        );
        assert_eq!(
            styles_cache.toc_catalog.default_hansi,
            standalone_toc.default_hansi
        );
        assert_eq!(
            styles_cache.toc_catalog.default_east_asia,
            standalone_toc.default_east_asia
        );
        assert_eq!(
            styles_cache.toc_catalog.default_cs,
            standalone_toc.default_cs
        );
        assert!(
            !styles_cache
                .toc_catalog
                .styles
                .contains_key("FallbackDecoy")
        );
        assert_eq!(
            styles_cache.toc_catalog.styles.len(),
            standalone_toc.styles.len() - 1
        );
        for (id, node) in &styles_cache.toc_catalog.styles {
            let standalone = standalone_toc
                .styles
                .get(id)
                .expect("active toc style should exist in standalone");
            assert_eq!(node.name, standalone.name);
            assert_eq!(node.based_on, standalone.based_on);
            assert_eq!(node.font_ascii, standalone.font_ascii);
            assert_eq!(node.font_hansi, standalone.font_hansi);
            assert_eq!(node.font_east_asia, standalone.font_east_asia);
            assert_eq!(
                node.has_right_dot_leader_tab,
                standalone.has_right_dot_leader_tab
            );
            assert_eq!(node.clears_tabs, standalone.clears_tabs);
        }

        let issue_tuples =
            |v: &[LintIssue]| -> Vec<(String, LintSeverity, Option<usize>, String, String)> {
                v.iter()
                    .map(|i| {
                        (
                            i.code.clone(),
                            i.severity,
                            i.para_idx,
                            i.message.clone(),
                            i.snippet.clone(),
                        )
                    })
                    .collect()
            };

        // 2. Verify parity across all four lint profiles and check exact scan counts.
        for profile in [
            LintProfile::General,
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            reset_lint_scan_counters();
            let cache = StylesLintCache::parse(Some(styles_xml));
            let scan = LintXmlScan::scan(doc_xml, &idx, &cache, profile);

            let consolidated_doc = lint_document_with_scan(
                doc_xml,
                None,
                Some(settings_xml),
                &idx,
                &cache,
                &scan,
                profile,
            );
            let consolidated_refusal = lint_word_windows_refusal_parts_with_scan(
                &pkg_parts,
                Some(settings_xml),
                None,
                None,
                &[],
                true,
                &scan,
            );
            let consolidated_fonts = lint_font_table_parts_with_scan(
                Some(font_table_xml),
                None,
                &cache,
                &scan,
                &pkg_parts,
                profile,
            );
            let counts = lint_scan_counters();
            assert_eq!(
                counts.doc_xml_scans, 1,
                "profile={profile:?} expected 1 doc_xml scan, got {counts:?}"
            );
            assert_eq!(
                counts.styles_xml_scans, 1,
                "profile={profile:?} expected 1 styles_xml scan, got {counts:?}"
            );
            assert_eq!(
                counts.inline_para_ppr_scans, 0,
                "profile={profile:?} expected 0 inline para pPr scans, got {counts:?}"
            );

            // Compare inline para pagination for every paragraph against standalone parser.
            for p in &idx.paragraphs {
                let standalone_inline = scan_inline_para_pagination(p.span.slice(doc_xml));
                let cached_inline = scan
                    .inline_para_pagination
                    .get(p.index)
                    .cloned()
                    .unwrap_or_default();
                assert_eq!(cached_inline.keep_next, standalone_inline.keep_next);
                assert_eq!(cached_inline.widow_control, standalone_inline.widow_control);
                assert_eq!(cached_inline.outline_lvl, standalone_inline.outline_lvl);
            }

            // Academic / Nature / Submission profile-specific scan fields.
            if matches!(
                profile,
                LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
            ) {
                // Compare dirty fields helper against standalone check_dirty_fields_on_open.
                let mut standalone_dirty = Vec::new();
                check_dirty_fields_on_open(doc_xml, &mut standalone_dirty);
                let mut scan_dirty = Vec::new();
                emit_dirty_fields_on_open(
                    scan.dirty_field_count,
                    scan.first_dirty_para,
                    &scan.first_dirty_snippet,
                    &mut scan_dirty,
                );
                assert_eq!(
                    issue_tuples(&scan_dirty),
                    issue_tuples(&standalone_dirty),
                    "dirty field parity for {profile:?}"
                );

                // Compare section page numbering audit against standalone wrapper.
                let standalone_sections =
                    crate::layout::audit_section_page_numbering(doc_xml).unwrap();
                let scan_sections = crate::layout::audit_section_page_numbering_with_slots(
                    doc_xml,
                    &scan.body_section_slots,
                )
                .unwrap();
                assert_eq!(
                    scan_sections, standalone_sections,
                    "section audit parity for {profile:?}"
                );

                // Compare superscript findings against standalone XML scanner.
                let standalone_sup = wordx_cite::scan_superscript_findings_in_part(
                    "word/document.xml",
                    doc_xml,
                    &idx,
                );
                let scan_sup = evaluate_superscript_findings_from_runs(
                    "word/document.xml",
                    doc_xml,
                    &idx,
                    &scan.sup_paragraphs,
                );
                assert_eq!(
                    scan_sup, standalone_sup,
                    "superscript parity for {profile:?}"
                );
            }

            // Compare refusal parts & font table parts against standalone wrappers.
            let standalone_refusal = lint_word_windows_refusal_parts(
                &pkg_parts,
                doc_xml,
                Some(settings_xml),
                None,
                None,
                &[],
                true,
            );
            assert_eq!(
                issue_tuples(&consolidated_refusal),
                issue_tuples(&standalone_refusal),
                "refusal parts parity for {profile:?}"
            );

            let standalone_fonts = lint_font_table_parts(
                Some(font_table_xml),
                None,
                doc_xml,
                Some(styles_xml),
                &pkg_parts,
                profile,
            );
            assert_eq!(
                issue_tuples(&consolidated_fonts),
                issue_tuples(&standalone_fonts),
                "font table parity for {profile:?}"
            );

            // Compare lint_document_with_settings wrapper output.
            let wrapper_doc = lint_document_with_settings(
                doc_xml,
                Some(styles_xml),
                None,
                Some(settings_xml),
                &idx,
                profile,
            );
            assert_eq!(
                issue_tuples(&consolidated_doc),
                issue_tuples(&wrapper_doc),
                "lint_document_with_settings parity for {profile:?}"
            );
        }
    }
}
