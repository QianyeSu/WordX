use std::collections::{BTreeMap, BTreeSet};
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
}
