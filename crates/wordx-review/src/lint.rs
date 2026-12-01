use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_cite::{SuperscriptIssueKind, scan_superscript_findings_in_part, validate_citations};
use wordx_span::DocumentIndex;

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

#[derive(Default)]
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
        "pingfang sc" | "pingfang tc" | "pingfang hk" | "hiragino sans" | "hiragino sans gb"
        | "hiragino kaku gothic pro" | "sf pro" | "sf pro text" | "sf pro display" | "sf mono"
        | "san francisco" | "apple color emoji" | "menlo" | "monaco" | "avenir"
        | "avenir next" | "lucida grande" | "geneva" | "heiti sc" | "stheiti" | "songti sc"
        | "kaiti sc" => Some("macOS-specific font may drift on Windows/Linux"),
        _ => None,
    }
}

#[derive(Default)]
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

fn scan_xml_spacing_and_rfonts(
    xml: &str,
    is_doc: bool,
    check_spacing: bool,
    issues: &mut Vec<LintIssue>,
    acc: &mut BTreeMap<String, FontAccum>,
    mut cjk: Option<&mut CjkLayoutStats>,
) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut fallback_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut math_depth = 0usize;
    let mut del_depth = 0usize;
    let mut in_run = false;
    let mut run_has_east_asia = false;
    let mut in_wt = false;
    let mut has_preserve = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:p" if is_doc => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    b"w:pPr" if !p_stack.is_empty() => ppr_depth += 1,
                    b"m:oMath" | b"m:oMathPara" => math_depth += 1,
                    b"w:del" if ppr_depth == 0 => del_depth += 1,
                    b"w:r" if is_doc && ppr_depth == 0 && math_depth == 0 && del_depth == 0 => {
                        in_run = true;
                        run_has_east_asia = false;
                    }
                    b"w:docGrid" => {
                        if let Some(st) = cjk.as_deref_mut() {
                            st.has_doc_grid = true;
                        }
                    }
                    b"w:rFonts" => {
                        if is_doc
                            && in_run
                            && e.attributes().flatten().any(|a| {
                                a.key.as_ref() == b"w:eastAsia"
                                    && a.value.iter().any(|b| !b.is_ascii_whitespace())
                            })
                        {
                            run_has_east_asia = true;
                        }
                        record_rfonts_attrs(
                            e,
                            if is_doc { p_stack.last().copied() } else { None },
                            acc,
                        );
                    }
                    b"w:t" if check_spacing || (is_doc && cjk.is_some()) => {
                        in_wt = true;
                        has_preserve = check_spacing
                            && e.attributes().flatten().any(|a| {
                                a.key.as_ref() == b"xml:space" && a.value.as_ref() == b"preserve"
                            });
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                if is_doc && qn.as_ref() == b"w:p" {
                    next_para_idx += 1;
                } else if qn.as_ref() == b"w:docGrid" {
                    if let Some(st) = cjk.as_deref_mut() {
                        st.has_doc_grid = true;
                    }
                } else if qn.as_ref() == b"w:rFonts" {
                    if is_doc
                        && in_run
                        && e.attributes().flatten().any(|a| {
                            a.key.as_ref() == b"w:eastAsia"
                                && a.value.iter().any(|b| !b.is_ascii_whitespace())
                        })
                    {
                        run_has_east_asia = true;
                    }
                    record_rfonts_attrs(
                        e,
                        if is_doc { p_stack.last().copied() } else { None },
                        acc,
                    );
                }
            }
            Ok(Event::Text(ref e)) if in_wt && fallback_depth == 0 => {
                if let Ok(t) = e.unescape() {
                    if check_spacing
                        && !has_preserve
                        && (t.starts_with(char::is_whitespace) || t.ends_with(char::is_whitespace))
                    {
                        issues.push(LintIssue {
                            code: "W001".to_string(),
                            severity: LintSeverity::Warning,
                            para_idx: p_stack.last().copied(),
                            message: "<w:t> has boundary whitespace without xml:space=\"preserve\""
                                .to_string(),
                            snippet: t.chars().take(60).collect(),
                        });
                    }
                    if is_doc && ppr_depth == 0 && math_depth == 0 && del_depth == 0 {
                        if let Some(st) = cjk.as_deref_mut() {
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
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 {
                    match qn.as_ref() {
                        b"w:t" if check_spacing || (is_doc && cjk.is_some()) => {
                            in_wt = false;
                            has_preserve = false;
                        }
                        b"w:r" if is_doc => {
                            in_run = false;
                            run_has_east_asia = false;
                        }
                        b"w:pPr" if !p_stack.is_empty() => ppr_depth = ppr_depth.saturating_sub(1),
                        b"m:oMath" | b"m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                        b"w:del" if ppr_depth == 0 => del_depth = del_depth.saturating_sub(1),
                        b"w:p" if is_doc => {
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

fn record_rfonts_attrs(
    e: &quick_xml::events::BytesStart<'_>,
    para_idx: Option<usize>,
    acc: &mut BTreeMap<String, FontAccum>,
) {
    let mut slot_values: Vec<(&'static str, String)> = Vec::new();
    for attr in e.attributes().flatten() {
        let slot = match attr.key.as_ref() {
            b"w:ascii" => Some("ascii"),
            b"w:hAnsi" => Some("hAnsi"),
            b"w:eastAsia" => Some("eastAsia"),
            b"w:cs" => Some("cs"),
            _ => None,
        };
        if let Some(slot_name) = slot {
            let val = String::from_utf8_lossy(&attr.value).trim().to_string();
            if !val.is_empty() {
                slot_values.push((slot_name, val));
            }
        }
    }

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
pub fn lint_document(
    xml: &str,
    index: &DocumentIndex,
    profile: LintProfile,
) -> Vec<LintIssue> {
    lint_document_with_styles(xml, None, index, profile)
}

fn year_hyphen_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(1\d{3}|20\d{2})-(1\d{3}|20\d{2})\b").unwrap())
}

fn ascii_neg_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|[^A-Za-z0-9_−–-])(-\d+(?:\.\d+)?)").unwrap())
}

fn upper_p_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bP\s*[<=]\s*0\.\d+").unwrap())
}

fn paren_acronym_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(([A-Z][A-Z0-9-]{1,10})s?\)").unwrap())
}

fn bureaucratic_plural_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b([A-Za-z]{3,})\((?:e?s)\)").unwrap())
}

fn paren_symbol_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(([^()\r\n]{1,24})\)").unwrap())
}

fn caption_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?:extended\s+data|supplementary)\s+)?(?:fig(?:ure)?\.?|table)\s*\d+|^(?:附?[图表])\s*\d+",
        )
        .unwrap()
    })
}

fn section_num_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:\d+(?:\.\d+)*\.?|[IVX]+\.)\s+\S+").unwrap())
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
            snippet: index.root_open_tag_span.slice(xml).chars().take(120).collect(),
        });
    }

    // Single pass over `xml`: W001 run-boundary spacing + w:rFonts + CJK docGrid/eastAsia extraction.
    let mut font_acc: BTreeMap<String, FontAccum> = BTreeMap::new();
    let mut cjk_stats = CjkLayoutStats::default();
    scan_xml_spacing_and_rfonts(
        xml,
        true,
        true,
        &mut issues,
        &mut font_acc,
        Some(&mut cjk_stats),
    );
    if let Some(sxml) = styles_xml {
        scan_rfonts(sxml, false, &mut font_acc);
    }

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

    if matches!(
        profile,
        LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
    ) {
        let re_year_hyphen = year_hyphen_regex();
        let re_ascii_neg = ascii_neg_regex();
        let re_upper_p = upper_p_regex();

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
                    message: "possible orphan <m:oMath> left outside <w:del> after sentence deletion".to_string(),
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
                if let Some(m) = re_year_hyphen.find(text) {
                    issues.push(LintIssue {
                        code: "W005".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: Some(p.index),
                        message: "ASCII hyphen '-' in year range; use En-dash '–' (U+2013)".to_string(),
                        snippet: m.as_str().to_string(),
                    });
                }
                if let Some(cap) = re_ascii_neg.captures(text) {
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
            if text.contains('P') {
                if let Some(m) = re_upper_p.find(text) {
                    issues.push(LintIssue {
                        code: "W006".to_string(),
                        severity: LintSeverity::Warning,
                        para_idx: Some(p.index),
                        message: "uppercase 'P' used in probability expression; use lowercase italic 'p'".to_string(),
                        snippet: m.as_str().to_string(),
                    });
                }
            }
        }

        if cjk_stats.total_cjk_chars >= 20 {
            if !cjk_stats.has_doc_grid {
                issues.push(LintIssue {
                    code: "CJK_LAYOUT_DRIFT".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: None,
                    message: "document contains >= 20 CJK characters without <w:docGrid> in <w:sectPr>; run `wordx format page --doc-grid lines-and-chars`".to_string(),
                    snippet: format!("cjk_chars={}", cjk_stats.total_cjk_chars),
                });
            }
            if cjk_stats.cjk_runs_missing_east_asia > 0 {
                issues.push(LintIssue {
                    code: "CJK_LAYOUT_DRIFT".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: cjk_stats.first_missing_para,
                    message: format!(
                        "{} CJK text run(s) lack w:eastAsia font attribute; run `wordx format text --east-asia 宋体`",
                        cjk_stats.cjk_runs_missing_east_asia
                    ),
                    snippet: cjk_stats.first_missing_snippet,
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

        // CITE_NAKED_SUPERSCRIPT & FMT_SUPERSCRIPT_LEAK: hardcoded citation / formatting leak checks.
        for finding in scan_superscript_findings_in_part("word/document.xml", xml, index) {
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
        check_academic_nomenclature_rules(xml, styles_xml, index, &mut issues);
    }

    // Cross-platform font drift check (using accumulated document + styles fonts).
    let font_audit = finalize_font_audit(font_acc);
    issues.extend(font_audit.drift_warnings);

    // PAG001 / PAG002: Heading keepNext and widow/orphan control checks resolving styles.xml basedOn chains.
    check_pagination_rules(xml, styles_xml, index, &mut issues);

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
            if let Ok(items) = crate::comments::parse_comments_full(cxml, doc_xml, comments_ext_xml) {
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

/// Checks `word/fontTable.xml` embedded font integrity (`FONT001`) across all profiles
/// and unembedded non-standard font usage (`FONT002`) under `LintProfile::Submission`.
pub fn lint_font_table_parts(
    font_table_xml: Option<&str>,
    font_table_rels_xml: Option<&str>,
    doc_xml: &str,
    styles_xml: Option<&str>,
    package_parts: &[String],
    profile: LintProfile,
) -> Vec<LintIssue> {
    let mut issues = Vec::new();
    let Ok(rep) = crate::format::audit_font_table(
        font_table_xml,
        font_table_rels_xml,
        doc_xml,
        styles_xml,
        package_parts,
    ) else {
        return issues;
    };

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

    issues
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

#[derive(Default)]
struct InlineParaPagination {
    outline_lvl: Option<u8>,
    keep_next: Option<bool>,
    widow_control: Option<bool>,
}

fn parse_w_on_off(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == b"w:val" {
            let v = String::from_utf8_lossy(&a.value).trim().to_ascii_lowercase();
            return !matches!(v.as_str(), "0" | "false" | "off");
        }
    }
    true
}

fn parse_styles_pagination_info(styles_xml: &str) -> StylesPaginationInfo {
    let mut info = StylesPaginationInfo::default();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut in_doc_defaults = false;
    let mut in_ppr_default = false;
    let mut in_default_ppr = false;
    let mut cur_style_id: Option<String> = None;
    let mut cur_node = StylePaginationNode::default();
    let mut in_style_ppr = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:docDefaults" => in_doc_defaults = true,
                b"w:pPrDefault" if in_doc_defaults => in_ppr_default = true,
                b"w:pPr" if in_ppr_default => in_default_ppr = true,
                b"w:style" => {
                    let mut is_para = true;
                    let mut sid = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            b"w:type" => is_para = a.value.as_ref() == b"paragraph",
                            b"w:styleId" => {
                                sid = Some(String::from_utf8_lossy(&a.value).into_owned());
                            }
                            _ => {}
                        }
                    }
                    cur_style_id = if is_para { sid } else { None };
                    cur_node = StylePaginationNode::default();
                    in_style_ppr = false;
                }
                b"w:pPr" if cur_style_id.is_some() => in_style_ppr = true,
                b"w:keepNext" if in_default_ppr => {
                    info.default_keep_next = Some(parse_w_on_off(e));
                }
                b"w:widowControl" if in_default_ppr => {
                    info.default_widow_control = Some(parse_w_on_off(e));
                }
                b"w:keepNext" if in_style_ppr => {
                    cur_node.keep_next = Some(parse_w_on_off(e));
                }
                b"w:widowControl" if in_style_ppr => {
                    cur_node.widow_control = Some(parse_w_on_off(e));
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                b"w:name" if cur_style_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val" {
                            cur_node.name = Some(String::from_utf8_lossy(&a.value).into_owned());
                        }
                    }
                }
                b"w:basedOn" if cur_style_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val" {
                            cur_node.based_on =
                                Some(String::from_utf8_lossy(&a.value).into_owned());
                        }
                    }
                }
                b"w:outlineLvl" if in_style_ppr => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val"
                            && let Ok(v) = String::from_utf8_lossy(&a.value).trim().parse::<u8>()
                        {
                            cur_node.outline_lvl = Some(v);
                        }
                    }
                }
                b"w:keepNext" if in_default_ppr => {
                    info.default_keep_next = Some(parse_w_on_off(e));
                }
                b"w:widowControl" if in_default_ppr => {
                    info.default_widow_control = Some(parse_w_on_off(e));
                }
                b"w:keepNext" if in_style_ppr => {
                    cur_node.keep_next = Some(parse_w_on_off(e));
                }
                b"w:widowControl" if in_style_ppr => {
                    cur_node.widow_control = Some(parse_w_on_off(e));
                }
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:pPr" if in_default_ppr => in_default_ppr = false,
                b"w:pPrDefault" => in_ppr_default = false,
                b"w:docDefaults" => in_doc_defaults = false,
                b"w:pPr" if in_style_ppr => in_style_ppr = false,
                b"w:style" => {
                    if let Some(id) = cur_style_id.take() {
                        info.styles.insert(id, std::mem::take(&mut cur_node));
                    }
                    in_style_ppr = false;
                }
                _ => {}
            },
            _ => {}
        }
    }

    info
}

fn scan_inline_para_pagination(para_xml: &str) -> InlineParaPagination {
    let mut inline = InlineParaPagination::default();
    if !para_xml.contains("<w:pPr") {
        return inline;
    }
    let mut reader = Reader::from_str(para_xml);
    let mut in_ppr = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:pPr" => in_ppr = true,
                b"w:keepNext" if in_ppr => inline.keep_next = Some(parse_w_on_off(e)),
                b"w:widowControl" if in_ppr => inline.widow_control = Some(parse_w_on_off(e)),
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_ppr => match e.name().as_ref() {
                b"w:keepNext" => inline.keep_next = Some(parse_w_on_off(e)),
                b"w:widowControl" => inline.widow_control = Some(parse_w_on_off(e)),
                b"w:outlineLvl" => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val"
                            && let Ok(v) = String::from_utf8_lossy(&a.value).trim().parse::<u8>()
                        {
                            inline.outline_lvl = Some(v);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:pPr" => break,
            _ => {}
        }
    }
    inline
}

impl StylesPaginationInfo {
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

fn check_pagination_rules(
    xml: &str,
    styles_xml: Option<&str>,
    index: &DocumentIndex,
    issues: &mut Vec<LintIssue>,
) {
    let styles_info = styles_xml
        .map(parse_styles_pagination_info)
        .unwrap_or_default();

    for p in &index.paragraphs {
        let p_xml = p.span.slice(xml);
        let inline = scan_inline_para_pagination(p_xml);
        let (is_heading, effective_keep_next, effective_widow_control) =
            styles_info.resolve_para_pagination(p.style.as_deref(), &inline);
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

fn check_academic_nomenclature_rules(
    xml: &str,
    styles_xml: Option<&str>,
    index: &DocumentIndex,
    issues: &mut Vec<LintIssue>,
) {
    let styles_info = styles_xml
        .map(parse_styles_pagination_info)
        .unwrap_or_default();

    let mut declared_acronyms: Vec<DeclaredAcronym> = Vec::new();
    let mut seen_acrs: BTreeSet<String> = BTreeSet::new();
    let mut acr_by_first_word: HashMap<String, Vec<usize>> = HashMap::new();
    let mut declared_symbols: HashMap<(String, String), usize> = HashMap::new();

    for p in &index.paragraphs {
        // ACR002: bureaucratic parenthetical plurals `(s)` / `(es)` in prose (math excluded via final_text).
        let raw_prose = p.final_text.trim();
        if !raw_prose.is_empty() {
            for cap in bureaucratic_plural_regex().captures_iter(raw_prose) {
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

        let p_xml = p.span.slice(xml);
        let text_cow: Cow<'_, str> = if p.has_math {
            Cow::Owned(extract_para_text_with_math(p_xml))
        } else {
            Cow::Borrowed(p.final_text.as_str())
        };
        let text = text_cow.trim();
        if text.is_empty() || is_heading_or_caption_para(p, p_xml, text, &styles_info) {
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
        for cap in paren_acronym_regex().captures_iter(text) {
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

        // SYM001: detect duplicate parenthetical symbol re-definitions `<term> (<symbol>)`.
        let mut flagged_sym_in_para: BTreeSet<(String, String)> = BTreeSet::new();
        for cap in paren_symbol_regex().captures_iter(text) {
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
                b"mc:Fallback" => fallback_depth += 1,
                b"w:del" => del_depth += 1,
                b"w:pPr" => ppr_depth += 1,
                b"w:rPr" | b"m:rPr" => rpr_depth += 1,
                b"w:instrText" | b"w:delInstrText" => instr_depth += 1,
                b"w:t" | b"m:t"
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
                if matches!(e.name().as_ref(), b"w:tab" | b"w:br" | b"w:cr") {
                    out.push(' ');
                }
            }
            Ok(Event::Text(ref e)) if in_text_elem => {
                if let Ok(t) = e.unescape() {
                    out.push_str(t.as_ref());
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                b"w:del" => del_depth = del_depth.saturating_sub(1),
                b"w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                b"w:rPr" | b"m:rPr" => rpr_depth = rpr_depth.saturating_sub(1),
                b"w:instrText" | b"w:delInstrText" => instr_depth = instr_depth.saturating_sub(1),
                b"w:t" | b"m:t" => in_text_elem = false,
                _ => {}
            },
            _ => {}
        }
    }

    out
}

fn is_heading_or_caption_para(
    p: &wordx_span::ParagraphSpan,
    p_xml: &str,
    trimmed_text: &str,
    styles_info: &StylesPaginationInfo,
) -> bool {
    let inline = if p_xml.contains("<w:pPr") {
        scan_inline_para_pagination(p_xml)
    } else {
        InlineParaPagination::default()
    };
    let (is_heading_pag, _, _) =
        styles_info.resolve_para_pagination(p.style.as_deref(), &inline);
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

    caption_prefix_regex().is_match(trimmed_text) || is_standalone_section_header(trimmed_text)
}

fn is_heading_or_caption_style_name(raw: &str) -> bool {
    if crate::stats::infer_heading_level_from_name(raw).is_some() {
        return true;
    }
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("heading")
        || lower.contains("caption")
        || lower == "title"
        || lower == "subtitle"
        || lower == "abstract"
        || lower.starts_with("title ")
        || lower.starts_with("标题")
        || lower.contains("图题")
        || lower.contains("表题")
}

fn is_standalone_section_header(trimmed: &str) -> bool {
    if trimmed.is_empty()
        || trimmed.contains('(')
        || trimmed.contains('（')
        || trimmed.ends_with(['.', '!', '?', ';', ',', ':', '。', '！', '？', '；', '，', '：'])
    {
        return false;
    }
    if trimmed.split_whitespace().count() > 10 {
        return false;
    }
    if section_num_prefix_regex().is_match(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "abstract"
            | "introduction"
            | "background"
            | "methods"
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
            | "references"
            | "data availability"
            | "code availability"
            | "author contributions"
            | "competing interests"
            | "extended data"
            | "supplementary information"
            | "摘要"
            | "引言"
            | "方法"
            | "数据与方法"
            | "结果"
            | "讨论"
            | "结果与讨论"
            | "结论"
            | "参考文献"
    )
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
        "cos" | "sin"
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
        assert!(rep_drift
            .drift_warnings
            .iter()
            .all(|w| w.code == "FONT_PLATFORM_DRIFT" && w.severity == LintSeverity::Warning));

        let idx_drift = DocumentIndex::parse(drift_doc).unwrap();
        let lint_issues = lint_document(drift_doc, &idx_drift, LintProfile::General);
        assert!(lint_issues.iter().any(|i| i.code == "FONT_PLATFORM_DRIFT"));

        let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t> leading</w:t></w:r></w:p></w:body></w:document>"#;
        let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
        let combined = lint_document_with_styles(clean_doc, Some(styles), &idx_clean, LintProfile::General);
        assert!(combined.iter().any(|i| i.code == "W001"));
        assert!(combined.iter().any(|i| i.code == "FONT_PLATFORM_DRIFT" && i.snippet.contains("Segoe UI")));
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
        assert!(cjk_warnings.iter().any(|i| i.message.contains("w:eastAsia")));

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
        assert!(issues.iter().any(|i| i.code == "OMML002" && i.para_idx == Some(0)));
        assert!(issues.iter().any(|i| i.code == "OMML003" && i.para_idx == Some(0)));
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
                issues.iter().any(|i| i.code == code && i.severity == LintSeverity::Error),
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
        assert!(academic_issues.is_empty(), "unexpected issues: {academic_issues:?}");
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
        assert!(xref001.iter().any(|i| i.message.contains("PAGEREF") && i.message.contains("_GoneTarget")));
        assert!(xref001.iter().any(|i| i.message.contains("REF") && i.message.contains("_MissingFig")));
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
        assert!(!issues_good.iter().any(|i| i.code == "XREF001" || i.code == "XREF002"), "{issues_good:?}");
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
        let parts = vec!["word/document.xml".to_string(), "word/fontTable.xml".to_string()];

        let gen_issues = lint_font_table_parts(
            Some(ft_xml),
            Some(ft_rels),
            doc,
            None,
            &parts,
            LintProfile::General,
        );
        assert!(gen_issues.iter().any(|i| i.code == "FONT001" && i.severity == LintSeverity::Error));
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
        assert!(sub.iter().any(|i| i.code == "FONT002" && i.message.contains("CustomDisplay")));
        assert!(!sub.iter().any(|i| i.code == "FONT002" && i.message.contains("Times New Roman")));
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
        assert!(sub_issues.iter().any(|i| i.code == "CITE_NAKED_SUPERSCRIPT"));
        assert!(sub_issues.iter().any(|i| i.code == "FMT_SUPERSCRIPT_LEAK"));
    }

    #[test]
    fn acr001_catches_bounce_backs_and_exempts_headings_and_captions() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Greenhouse gas forcing in climate models</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Anthropogenic greenhouse gas (GHG) emissions drive effective radiative forcing (ERF), weakening the Hadley circulation (HC) and shifting the intertropical convergence zone (ITCZ) (IPCC, 2021) (Fig. 1) (II).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Under GHG forcing, HC weakens while ITCZ shifts poleward (2020).</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Effective radiative forcing and greenhouse gas response</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>1. Greenhouse gas response</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 1 Observed greenhouse gases and effective radiative forcing changes.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 2 Changes in Hadley circulation and intertropical convergence zone.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 Summary of greenhouse gas experiments.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Caption"/></w:pPr><w:r><w:t>图1 Greenhouse gas sensitivity.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>These greenhouse gases increase effective radiative forcing across the intertropical convergence zone.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let gen_issues = lint_document(doc, &idx, LintProfile::General);
        assert!(gen_issues.iter().all(|i| i.code != "ACR001"));

        for prof in [LintProfile::Academic, LintProfile::Nature, LintProfile::Submission] {
            let issues = lint_document(doc, &idx, prof);
            let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
            assert_eq!(acr001.len(), 3, "expected 3 ACR001 bounce-backs in final body para only: {acr001:?}");
            assert!(acr001.iter().all(|i| i.para_idx == Some(9)));
            assert!(acr001.iter().any(|i| i.message.contains("GHG")));
            assert!(acr001.iter().any(|i| i.message.contains("ERF")));
            assert!(acr001.iter().any(|i| i.message.contains("ITCZ")));
        }
    }

    #[test]
    fn acr002_catches_bureaucratic_plurals_and_ignores_math_and_trig() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>We analyze greenhouse gas(es), CMIP6 model(s), and forcing trend(s), plus cos(s) and max(s).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Inside math: </w:t></w:r><m:oMath><m:r><m:t>model(s) + cos(s)</m:t></m:r></m:oMath><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert!(lint_document(doc, &idx, LintProfile::General).iter().all(|i| i.code != "ACR002"));

        let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
        let acr002: Vec<_> = nature_issues.iter().filter(|i| i.code == "ACR002").collect();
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
            r#"<w:p><w:r><w:t>The meridional overturning streamfunction (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) and sea-level pressure gradient (PSLy) measure circulation strength.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Later, the streamfunction </w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t> and pressure gradient PSLy change smoothly at 500 (hPa), 100 (km), 10 (yr), 5 (m s−1), f(ψ), panel (a), panel (b), and eq (1).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 1 The streamfunction (ψ) and gradient (PSLy) across panels (a)–(h).</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Repeating streamfunction (ψ) and gradient (</w:t></w:r><m:oMath><m:sSub><m:e><m:r><m:t>PSL</m:t></m:r></m:e><m:sub><m:r><m:t>y</m:t></m:r></m:sub></m:sSub></m:oMath><w:r><w:t>) at 850 (hPa) and panel (c).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert!(lint_document(doc, &idx, LintProfile::General).iter().all(|i| i.code != "SYM001"));

        let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
        let sym001: Vec<_> = nature_issues.iter().filter(|i| i.code == "SYM001").collect();
        assert_eq!(sym001.len(), 2, "{sym001:?}");
        assert!(sym001.iter().all(|i| i.para_idx == Some(3)));
        assert!(sym001.iter().any(|i| i.message.contains("streamfunction (ψ)")));
        assert!(sym001.iter().any(|i| i.message.contains("gradient (PSLy)")));
    }

    #[test]
    fn academic_nomenclature_1500_paragraphs_stays_clean() {
        let mut doc = String::from(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        );
        doc.push_str(
            r#"<w:p><w:r><w:t>Effective radiative forcing (ERF) and streamfunction (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) are diagnosed.</w:t></w:r></w:p>"#,
        );
        for i in 1..1500 {
            doc.push_str(&format!(
                r#"<w:p><w:r><w:t>In simulation {i}, ERF drives changes in streamfunction ψ without bounce-backs.</w:t></w:r></w:p>"#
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
}
