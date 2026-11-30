use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_cite::validate_citations;
use wordx_span::DocumentIndex;

/// Linting strictness profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintProfile {
    General,
    Academic,
    Nature,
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

fn scan_rfonts(xml: &str, is_doc: bool, acc: &mut BTreeMap<String, FontAccum>) {
    let mut dummy_issues = Vec::new();
    scan_xml_spacing_and_rfonts(xml, is_doc, false, &mut dummy_issues, acc);
}

fn scan_xml_spacing_and_rfonts(
    xml: &str,
    is_doc: bool,
    check_spacing: bool,
    issues: &mut Vec<LintIssue>,
    acc: &mut BTreeMap<String, FontAccum>,
) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut fallback_depth = 0usize;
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
                    b"w:rFonts" => {
                        record_rfonts_attrs(
                            e,
                            if is_doc { p_stack.last().copied() } else { None },
                            acc,
                        );
                    }
                    b"w:t" if check_spacing => {
                        in_wt = true;
                        has_preserve = e.attributes().flatten().any(|a| {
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
                } else if qn.as_ref() == b"w:rFonts" {
                    record_rfonts_attrs(
                        e,
                        if is_doc { p_stack.last().copied() } else { None },
                        acc,
                    );
                }
            }
            Ok(Event::Text(ref e)) if check_spacing && in_wt && fallback_depth == 0 => {
                if !has_preserve {
                    if let Ok(t) = e.unescape() {
                        if t.starts_with(char::is_whitespace) || t.ends_with(char::is_whitespace) {
                            issues.push(LintIssue {
                                code: "W001".to_string(),
                                severity: LintSeverity::Warning,
                                para_idx: p_stack.last().copied(),
                                message: "<w:t> has boundary whitespace without xml:space=\"preserve\"".to_string(),
                                snippet: t.chars().take(60).collect(),
                            });
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else if fallback_depth == 0 {
                    if check_spacing && qn.as_ref() == b"w:t" {
                        in_wt = false;
                        has_preserve = false;
                    } else if is_doc && qn.as_ref() == b"w:p" {
                        p_stack.pop();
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

    // Single pass over `xml`: W001 run-boundary spacing + w:rFonts extraction.
    let mut font_acc: BTreeMap<String, FontAccum> = BTreeMap::new();
    scan_xml_spacing_and_rfonts(xml, true, true, &mut issues, &mut font_acc);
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
    }

    if matches!(profile, LintProfile::Academic | LintProfile::Nature) {
        let re_year_hyphen = Regex::new(r"\b(1\d{3}|20\d{2})-(1\d{3}|20\d{2})\b").unwrap();
        let re_ascii_neg = Regex::new(r"(?:^|[^A-Za-z0-9_−–-])(-\d+(?:\.\d+)?)").unwrap();
        let re_upper_p = Regex::new(r"\bP\s*[<=]\s*0\.\d+").unwrap();

        for p in &index.paragraphs {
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

            // W006: Uppercase P < 0.05 / P = 0.01 statistical p-value.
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

    // Cross-platform font drift check (using accumulated document + styles fonts).
    let font_audit = finalize_font_audit(font_acc);
    issues.extend(font_audit.drift_warnings);

    issues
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
}
