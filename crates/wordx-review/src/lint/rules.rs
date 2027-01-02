use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use wordx_span::DocumentIndex;

use super::fonts::{classify_os_specific_font, is_cjk_char};
use super::nomenclature::{
    collect_bibliography_field_para_indices, is_explicit_numbered_heading_text,
    is_reference_or_bibliography_style_name, is_standalone_caption_text,
    is_standalone_reference_entry,
};
use super::styles_cache::{StylesLintCache, StylesPaginationInfo, TocStylesCatalog};
use super::xml_scan::{InlineParaPagination, LintXmlScan};
use super::{LintIssue, LintSeverity};

pub(super) fn is_update_fields_truthy(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == "w:val" {
            let v = a.value.trim().to_ascii_lowercase();
            return matches!(v.as_str(), "true" | "1" | "on");
        }
    }
    true
}

pub(super) fn emit_dirty_fields_on_open(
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

pub(super) fn has_truthy_dirty_attr(e: &quick_xml::events::BytesStart<'_>) -> bool {
    e.attributes().flatten().any(|a| {
        a.key.as_ref() == "w:dirty" && {
            let v = a.value.trim();
            v.eq_ignore_ascii_case("true") || v == "1"
        }
    })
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

pub(super) fn check_compat_and_degraded_quote(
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

pub(super) fn count_num_pic_bullets(numbering_xml: &str) -> usize {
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

pub(super) fn has_mark_as_final_true(custom_xml: &str) -> bool {
    let Ok((props, _)) = crate::meta::parse_custom_properties(custom_xml) else {
        return false;
    };
    props
        .get("_MarkAsFinal")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1"))
}

pub(super) fn check_pagination_rules_with_scan(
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

pub(super) fn parse_xml_on_off(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match wordx_span::attr_value_lossy(e, "w:val") {
        None => true,
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ),
    }
}

pub(super) fn is_nonzero_char_spacing(raw: &str) -> bool {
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

pub(super) fn is_non_100_width_scale(raw: &str) -> bool {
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

pub(super) fn is_bibliography_style_name(name_or_id: &str) -> bool {
    let low = name_or_id.trim().to_ascii_lowercase();
    let compact = low.replace(' ', "");
    matches!(
        compact.as_str(),
        "bibliography" | "references" | "zoterobibliography" | "参考文献"
    )
}

fn contains_ascii_case_insensitive(haystack: &str, needle_ascii_lower: &str) -> bool {
    let needle = needle_ascii_lower.as_bytes();
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn is_title_or_subtitle_style_key(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.eq_ignore_ascii_case("title")
        || trimmed.eq_ignore_ascii_case("subtitle")
        || trimmed == "标题"
        || trimmed == "副标题"
}

fn is_caption_style_key(raw: &str) -> bool {
    let trimmed = raw.trim();
    contains_ascii_case_insensitive(trimmed, "caption")
        || trimmed.contains("图题")
        || trimmed.contains("表题")
}

fn is_normal_like_style_id(sid: &str) -> bool {
    let trimmed = sid.trim();
    trimmed.eq_ignore_ascii_case("normal")
        || trimmed.eq_ignore_ascii_case("a")
        || trimmed.eq_ignore_ascii_case("bodytext")
        || trimmed.eq_ignore_ascii_case("body text")
        || trimmed == "正文"
}

fn is_normal_like_style_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("normal")
        || trimmed.eq_ignore_ascii_case("body text")
        || trimmed == "正文"
}

struct ResolvedStyleMeta {
    style_eff: Option<crate::styles::StyleRuntimeInfo>,
    is_heading: bool,
    is_title: bool,
    is_caption: bool,
    is_ref_or_bib: bool,
    is_bib: bool,
    is_normal_like: bool,
    inferred_outline_lvl: Option<u8>,
}

impl ResolvedStyleMeta {
    fn none_fallback() -> Self {
        Self {
            style_eff: None,
            is_heading: false,
            is_title: false,
            is_caption: false,
            is_ref_or_bib: false,
            is_bib: false,
            is_normal_like: true,
            inferred_outline_lvl: None,
        }
    }
}

fn resolve_style_meta(
    sid: &str,
    styles_cat: Option<&crate::styles::StylesRuntimeCatalog>,
) -> ResolvedStyleMeta {
    let style_eff = styles_cat.map(|cat| cat.resolve(sid));
    let style_name = style_eff.as_ref().and_then(|s| s.name.as_deref());

    let is_heading = styles_cat
        .map(|c| c.is_heading_style(sid))
        .unwrap_or_else(|| crate::stats::infer_heading_level_from_name(sid).is_some());
    let is_title = is_title_or_subtitle_style_key(sid)
        || style_name.is_some_and(is_title_or_subtitle_style_key);
    let is_caption = is_caption_style_key(sid) || style_name.is_some_and(is_caption_style_key);
    let is_ref_or_bib = is_reference_or_bibliography_style_name(sid)
        || style_name.is_some_and(is_reference_or_bibliography_style_name);
    let is_bib =
        is_bibliography_style_name(sid) || style_name.is_some_and(is_bibliography_style_name);
    let is_normal_like =
        is_normal_like_style_id(sid) || style_name.is_some_and(is_normal_like_style_name);
    let inferred_outline_lvl = style_eff
        .as_ref()
        .and_then(|s| s.outline_lvl)
        .filter(|&l| l <= 8)
        .or_else(|| {
            if style_eff
                .as_ref()
                .and_then(|s| s.outline_lvl)
                .is_some_and(|l| l >= 9)
            {
                None
            } else {
                crate::stats::infer_heading_level_from_name(sid)
                    .map(|lvl| lvl.saturating_sub(1))
                    .or_else(|| {
                        style_name
                            .and_then(crate::stats::infer_heading_level_from_name)
                            .map(|lvl| lvl.saturating_sub(1))
                    })
            }
        });

    ResolvedStyleMeta {
        style_eff,
        is_heading,
        is_title,
        is_caption,
        is_ref_or_bib,
        is_bib,
        is_normal_like,
        inferred_outline_lvl,
    }
}

pub(super) fn check_format_numbering_and_layout_rules_with_scan(
    xml: &str,
    numbering_xml: Option<&str>,
    index: &DocumentIndex,
    styles: &StylesLintCache,
    scan: &LintXmlScan,
    issues: &mut Vec<LintIssue>,
) {
    let styles_cat = styles.runtime_catalog.as_ref();
    check_format_numbering_and_layout_rules_with_scan_and_resolver(
        xml,
        numbering_xml,
        index,
        styles,
        scan,
        issues,
        |sid| resolve_style_meta(sid, styles_cat),
    );
}

fn check_format_numbering_and_layout_rules_with_scan_and_resolver<F>(
    xml: &str,
    numbering_xml: Option<&str>,
    index: &DocumentIndex,
    styles: &StylesLintCache,
    scan: &LintXmlScan,
    issues: &mut Vec<LintIssue>,
    mut resolve_style: F,
) where
    F: FnMut(&str) -> ResolvedStyleMeta,
{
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
    let mut resolved_style_cache: HashMap<&str, ResolvedStyleMeta> = HashMap::new();
    let none_style_meta = ResolvedStyleMeta::none_fallback();

    for p in &index.paragraphs {
        let Some(scan) = para_scans.get(&p.index) else {
            continue;
        };
        let eff_sid = p.style.as_deref().or_else(|| {
            styles_cat
                .as_ref()
                .and_then(|c| c.default_paragraph_style_id.as_deref())
        });
        let style_meta = match eff_sid {
            Some(sid) => resolved_style_cache
                .entry(sid)
                .or_insert_with(|| resolve_style(sid)),
            None => &none_style_meta,
        };
        let style_eff = style_meta.style_eff.as_ref();
        let style_is_heading = style_meta.is_heading;
        let style_is_title = style_meta.is_title;

        let trimmed = p.final_text.trim();
        let is_caption_para = style_meta.is_caption || is_standalone_caption_text(trimmed);
        let is_bib_para = scan.in_zotero_bibl_field
            || bib_field_paras.contains(&p.index)
            || style_meta.is_ref_or_bib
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
            let style_is_bib = style_meta.is_bib;
            if scan.in_zotero_bibl_field || style_is_bib {
                let eff_snap = scan
                    .inline_snap_to_grid
                    .or_else(|| style_eff.and_then(|s| s.snap_to_grid));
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
        let eff_outline_lvl = match scan.inline_outline_lvl {
            Some(l) if l >= 9 => None,
            Some(l) => Some(l),
            None => style_meta.inferred_outline_lvl,
        };

        let is_normal_like_style = style_meta.is_normal_like;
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
                        if let (Some(hf), Some(lf)) = (head_font, lvl_eff_font)
                            && !hf.eq_ignore_ascii_case(lf)
                        {
                            diffs.push(format!("font '{lf}' != '{hf}'"));
                        }
                        if let (Some(hea), Some(lea)) = (head_ea, lvl_eff_ea)
                            && !hea.eq_ignore_ascii_case(lea)
                        {
                            diffs.push(format!("eastAsia '{lea}' != '{hea}'"));
                        }
                        if let (Some(hs), Some(ls)) = (head_size, lvl_eff_size)
                            && hs != ls
                        {
                            diffs.push(format!(
                                "size {}pt != {}pt",
                                ls as f32 / 2.0,
                                hs as f32 / 2.0
                            ));
                        }
                        if let (Some(hc), Some(lc)) = (head_color, lvl_eff_color)
                            && !hc.eq_ignore_ascii_case(lc)
                        {
                            diffs.push(format!("color #{lc} != #{hc}"));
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
    if any_active_line_pitch
        && !any_bib_para_flagged
        && let Some(ref cat) = styles_cat
    {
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

pub(super) fn has_toc_field(index: &DocumentIndex) -> bool {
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
pub(super) fn audit_toc_styles_with_catalog(cat: &TocStylesCatalog, issues: &mut Vec<LintIssue>) {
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
    use crate::lint::LintProfile;
    use crate::lint::styles_cache::StylesLintCache;

    #[test]
    fn style_resolution_memoizes_per_distinct_style_id_across_repeated_paragraphs() {
        let styles_xml = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CAPTION"><w:name w:val="Figure Caption"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let mut doc = String::from(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        for i in 0..12 {
            doc.push_str(&format!(
                r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Body paragraph {i}.</w:t></w:r></w:p>"#
            ));
        }
        for i in 0..6 {
            doc.push_str(&format!(
                r#"<w:p><w:r><w:t>Default style fallback paragraph {i}.</w:t></w:r></w:p>"#
            ));
        }
        for i in 0..5 {
            doc.push_str(&format!(
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>{}. Section</w:t></w:r></w:p>"#,
                i + 1
            ));
        }
        for i in 0..4 {
            doc.push_str(&format!(
                r#"<w:p><w:pPr><w:pStyle w:val="CAPTION"/></w:pPr><w:r><w:t>Figure {}. Summary.</w:t></w:r></w:p>"#,
                i + 1
            ));
        }
        doc.push_str("</w:body></w:document>");

        let index = DocumentIndex::parse(&doc).unwrap();
        let styles = StylesLintCache::parse(Some(styles_xml));
        let scan = LintXmlScan::scan(&doc, &index, &styles, LintProfile::Academic);
        let styles_cat = styles.runtime_catalog.as_ref();

        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut issues = Vec::new();
        check_format_numbering_and_layout_rules_with_scan_and_resolver(
            &doc,
            None,
            &index,
            &styles,
            &scan,
            &mut issues,
            |sid| {
                *counts.entry(sid.to_string()).or_default() += 1;
                resolve_style_meta(sid, styles_cat)
            },
        );

        assert_eq!(counts.len(), 3, "expected 3 distinct styleIds: {counts:?}");
        assert_eq!(counts.get("Normal"), Some(&1));
        assert_eq!(counts.get("Heading1"), Some(&1));
        assert_eq!(counts.get("CAPTION"), Some(&1));
    }

    #[test]
    fn style_resolution_skips_resolver_when_effective_style_id_is_none() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>1.2 Unstyled Pseudo Heading</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Unstyled body paragraph.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let index = DocumentIndex::parse(doc).unwrap();
        let styles = StylesLintCache::parse(None);
        let scan = LintXmlScan::scan(doc, &index, &styles, LintProfile::Academic);

        let mut resolve_calls = 0usize;
        let mut issues = Vec::new();
        check_format_numbering_and_layout_rules_with_scan_and_resolver(
            doc,
            None,
            &index,
            &styles,
            &scan,
            &mut issues,
            |sid| {
                resolve_calls += 1;
                resolve_style_meta(sid, None)
            },
        );

        assert_eq!(resolve_calls, 0);
        assert!(
            issues.iter().any(|i| i.code == "FMT_TOC_PSEUDO_HEADING"),
            "unstyled bold numbered paragraph should still be treated as normal-like: {issues:?}"
        );
    }
}
