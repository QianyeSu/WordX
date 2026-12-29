use std::cell::Cell;
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_cite::{
    SuperscriptIssueKind, evaluate_superscript_findings_from_runs, validate_citations,
};
use wordx_span::DocumentIndex;

mod fonts;
mod nomenclature;
mod rules;
mod styles_cache;
mod xml_scan;

#[cfg(test)]
mod tests;

pub use fonts::{
    audit_document_fonts, detect_mojibake_font, lint_font_table_parts,
    lint_font_table_parts_with_scan, lint_mojibake_font_table_xml, lint_mojibake_rfonts_in_xml,
};
pub use styles_cache::StylesLintCache;
pub use xml_scan::LintXmlScan;

use fonts::{finalize_font_audit, finalize_mojibake_issues_ref, merge_font_acc};
use nomenclature::{
    check_academic_nomenclature_rules_with_scan, is_reference_or_bibliography_style_para,
};
pub(crate) use nomenclature::{
    collect_bibliography_field_para_indices, is_bibliography_field_instr, is_caption_prose_starter,
    is_explicit_numbered_heading_text, is_list_fragment_text,
    is_reference_or_bibliography_style_name, is_standalone_caption_text,
    is_standalone_reference_entry,
};
use rules::{
    check_compat_and_degraded_quote, check_format_numbering_and_layout_rules_with_scan,
    check_pagination_rules_with_scan, count_num_pic_bullets, emit_dirty_fields_on_open,
    has_mark_as_final_true, is_update_fields_truthy,
};
use xml_scan::{find_nested_sdts_in_xml, scan_note_pr_presence};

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

/// Evaluates the Word-for-Windows refusal rules using pre-computed
/// [`crate::validate_scan::PartValidationScan`] results instead of re-parsing XML parts.
pub fn lint_word_windows_refusal_from_scans(
    package_parts: &[String],
    doc_scan: &crate::validate_scan::PartValidationScan,
    settings_scan: Option<&crate::validate_scan::PartValidationScan>,
    numbering_scan: Option<&crate::validate_scan::PartValidationScan>,
    custom_xml: Option<&str>,
    extra_story_scans: &[(&str, &crate::validate_scan::PartValidationScan)],
    check_doc_nested_sdt: bool,
) -> Vec<LintIssue> {
    let mut issues = Vec::new();

    let has_footnotes_part = package_parts.iter().any(|p| p == "word/footnotes.xml");
    let has_endnotes_part = package_parts.iter().any(|p| p == "word/endnotes.xml");

    for (part_name, scan) in std::iter::once(("word/document.xml", doc_scan))
        .chain(settings_scan.map(|s| ("word/settings.xml", s)))
    {
        if scan.has_footnote_pr && !has_footnotes_part {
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
        if scan.has_endnote_pr && !has_endnotes_part {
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
    }

    if let (Some(cxml), Some(nscan)) = (custom_xml, numbering_scan)
        && has_mark_as_final_true(cxml)
    {
        let pic_bullets = nscan.num_pic_bullet_count;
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

    let doc_iter = check_doc_nested_sdt.then_some(("word/document.xml", doc_scan));
    for (part_name, scan) in doc_iter
        .into_iter()
        .chain(extra_story_scans.iter().copied())
    {
        for (para_idx, snippet) in &scan.nested_sdts {
            issues.push(LintIssue {
                code: "WIN_NESTED_SDT".to_string(),
                severity: LintSeverity::Error,
                para_idx: *para_idx,
                message: format!(
                    "{part_name}: nested <w:sdt> inside <w:sdtContent> (Word for Windows refuses to open)"
                ),
                snippet: snippet.clone(),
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
