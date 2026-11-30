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

/// Runs deterministic structural, citation, math, spacing, and academic
/// typography checks across `word/document.xml`.
pub fn lint_document(
    xml: &str,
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

    // W001: <w:t> with boundary whitespace missing xml:space="preserve".
    check_run_boundary_spacing(xml, &mut issues);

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

    issues
}

fn check_run_boundary_spacing(xml: &str, issues: &mut Vec<LintIssue>) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut para_idx: Option<usize> = None;
    let mut next_para_idx = 0usize;
    let mut in_wt = false;
    let mut has_preserve = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:p" => {
                    para_idx = Some(next_para_idx);
                    next_para_idx += 1;
                }
                b"w:t" => {
                    in_wt = true;
                    has_preserve = e.attributes().flatten().any(|a| {
                        a.key.as_ref() == b"xml:space" && a.value.as_ref() == b"preserve"
                    });
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) if e.name().as_ref() == b"w:p" => {
                next_para_idx += 1;
            }
            Ok(Event::Text(ref e)) if in_wt => {
                if !has_preserve {
                    if let Ok(t) = e.unescape() {
                        if t.starts_with(char::is_whitespace) || t.ends_with(char::is_whitespace) {
                            issues.push(LintIssue {
                                code: "W001".to_string(),
                                severity: LintSeverity::Warning,
                                para_idx,
                                message: "<w:t> has boundary whitespace without xml:space=\"preserve\"".to_string(),
                                snippet: t.chars().take(60).collect(),
                            });
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:t" => {
                    in_wt = false;
                    has_preserve = false;
                }
                b"w:p" => para_idx = None,
                _ => {}
            },
            _ => {}
        }
    }
}
