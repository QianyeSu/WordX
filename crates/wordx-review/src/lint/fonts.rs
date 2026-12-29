use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;

use super::styles_cache::StylesLintCache;
use super::xml_scan::{LintXmlScan, SpacingAndRfontsScanner, scan_rfonts};
use super::{
    FontAuditReport, FontUsage, LintIssue, LintProfile, LintSeverity, record_doc_xml_scan,
    record_styles_xml_scan,
};

#[derive(Clone, Default)]
pub(super) struct FontAccum {
    slots: BTreeSet<String>,
    pub(super) occurrences: usize,
    pub(super) first_para_idx: Option<usize>,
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

pub(super) fn classify_os_specific_font(name: &str) -> Option<&'static str> {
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
pub(super) struct CjkLayoutStats {
    pub(super) total_cjk_chars: usize,
    pub(super) has_doc_grid: bool,
    pub(super) cjk_runs_missing_east_asia: usize,
    pub(super) first_missing_para: Option<usize>,
    pub(super) first_missing_snippet: String,
}

pub(super) fn is_cjk_char(ch: char) -> bool {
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

pub(super) fn extract_rfonts_slots(
    e: &quick_xml::events::BytesStart<'_>,
) -> Vec<(&'static str, String)> {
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

pub(super) fn commit_rfonts_slots(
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

pub(super) fn finalize_font_audit(acc: BTreeMap<String, FontAccum>) -> FontAuditReport {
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

pub(super) fn merge_font_acc(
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

/// Detects common UTF-8-decoded-as-GBK mojibake Chinese font names and returns
/// the intended Chinese font name when recognized.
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
pub(super) struct MojibakeAccum {
    pub(super) suggested: &'static str,
    pub(super) occurrences: usize,
    pub(super) first_para_idx: Option<usize>,
    pub(super) first_snippet: String,
}

pub(super) fn finalize_mojibake_issues_ref(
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
    let mut scanner = SpacingAndRfontsScanner::new(is_doc, false, true, false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => scanner.on_event(&ev),
        }
    }
    finalize_mojibake_issues(part_name, scanner.mojibake)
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
