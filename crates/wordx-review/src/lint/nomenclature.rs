use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use wordx_span::DocumentIndex;

use super::rules::is_bibliography_style_name;
use super::styles_cache::StylesPaginationInfo;
use super::xml_scan::InlineParaPagination;
use super::{LintIssue, LintSeverity};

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
struct DeclaredAcronym {
    acr: String,
    phrase: String,
    words_lower: Vec<String>,
    para_idx: usize,
}

pub(super) fn check_academic_nomenclature_rules_with_scan(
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
            && raw_prose.contains('(')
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
        let has_open_paren = text.contains('(');
        if has_open_paren && let Some(re_acr) = paren_acronym_regex() {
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
        if has_open_paren && let Some(re_sym) = paren_symbol_regex() {
            let mut flagged_sym_in_para: BTreeSet<(String, String)> = BTreeSet::new();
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

pub(super) fn is_keywords_para(trimmed: &str) -> bool {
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

pub(super) fn is_heading_or_caption_para(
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

pub(super) fn has_heading_style_name(
    style_id: Option<&str>,
    styles_info: &StylesPaginationInfo,
) -> bool {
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

pub(super) fn is_reference_or_bibliography_style_para(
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
