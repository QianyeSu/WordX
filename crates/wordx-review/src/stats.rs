use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_cite::{CitationKind, DetectedCitation, detect_citations};
use wordx_span::{ByteSpan, DocumentIndex, ParagraphSpan, PatchSet};

use crate::ReviewError;
use crate::footnotes::{NoteKind, list_notes};

/// Which tracked-changes text projection to measure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatsView {
    #[default]
    Final,
    Original,
}

impl StatsView {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "final" => Ok(Self::Final),
            "original" => Ok(Self::Original),
            other => Err(ReviewError::Edit(format!(
                "invalid stats view '{other}' (expected final|original)"
            ))),
        }
    }
}

/// Options controlling document statistics computation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsOptions {
    pub view: StatsView,
    pub by_section: bool,
    pub exclude_tables: bool,
    pub include_footnotes: bool,
}

/// Word, character, and structural metrics for a single heading section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionStats {
    pub heading: String,
    pub level: u8,
    pub start_p_idx: usize,
    pub end_p_idx: usize,
    pub en_words: usize,
    pub cjk_chars: usize,
    pub total_words_equivalent: usize,
    pub chars_no_spaces: usize,
    pub chars_with_spaces: usize,
    pub paragraphs: usize,
    pub non_empty_paragraphs: usize,
    pub tables: usize,
    pub figures: usize,
}

/// Aggregated document statistics across body text, structure, and optional footnotes/sections.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DocStatsReport {
    pub en_words: usize,
    pub cjk_chars: usize,
    pub total_words_equivalent: usize,
    pub chars_no_spaces: usize,
    pub chars_with_spaces: usize,
    pub paragraphs: usize,
    pub non_empty_paragraphs: usize,
    pub tables: usize,
    pub figures: usize,
    pub equations: usize,
    pub citations: usize,
    pub footnotes: usize,
    pub endnotes: usize,
    pub reading_time_minutes: f64,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub sections: Vec<SectionStats>,
}

/// Resolved hierarchical paragraph span for a single heading and its subsections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSectionSpan {
    pub title: String,
    pub level: u8,
    pub heading_para_idx: usize,
    pub start_para_idx: usize,
    pub end_para_idx_inclusive: usize,
}

/// Filter options for section-aware and body-only document statistics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsFilterOptions {
    pub body_only: bool,
    pub exclude_refs: bool,
    pub exclude_captions: bool,
    pub exclude_sections: Vec<String>,
    pub section: Option<String>,
    pub view: StatsView,
}

/// Document statistics report paired with section/filter exclusion metadata.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FilteredStatsReport {
    pub report: DocStatsReport,
    pub excluded_paragraphs: usize,
    pub excluded_words: usize,
    pub excluded_sections_matched: Vec<String>,
    pub active_section: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
struct TextMetrics {
    en_words: usize,
    cjk_chars: usize,
    chars_no_spaces: usize,
    chars_with_spaces: usize,
}

impl TextMetrics {
    fn add_assign(&mut self, other: Self) {
        self.en_words += other.en_words;
        self.cjk_chars += other.cjk_chars;
        self.chars_no_spaces += other.chars_no_spaces;
        self.chars_with_spaces += other.chars_with_spaces;
    }
}

/// Returns `true` for CJK Unified Ideographs, Extensions A–H, and Compatibility Ideographs.
pub fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x30000..=0x3134F
            | 0x31350..=0x323AF
            | 0x2F800..=0x2FA1F
    )
}

fn count_text_metrics(text: &str) -> TextMetrics {
    let mut m = TextMetrics::default();
    let mut in_en_word = false;

    for ch in text.chars() {
        m.chars_with_spaces += 1;
        if !ch.is_whitespace() {
            m.chars_no_spaces += 1;
        }
        if is_cjk_ideograph(ch) {
            if in_en_word {
                m.en_words += 1;
                in_en_word = false;
            }
            m.cjk_chars += 1;
        } else if ch.is_alphanumeric() {
            in_en_word = true;
        } else if matches!(ch, '\'' | '\u{2019}' | '-') && in_en_word {
            // Keep apostrophes and internal hyphens attached inside a single non-CJK word token.
        } else if in_en_word {
            m.en_words += 1;
            in_en_word = false;
        }
    }

    if in_en_word {
        m.en_words += 1;
    }
    m
}

/// Infers a 1-based heading level (`1..=9`) from a Word style name/ID (`Heading1`, `标题 2`, `Title`).
pub fn infer_heading_level_from_name(raw: &str) -> Option<u8> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "title" || trimmed == "标题" || trimmed == "標題" {
        return Some(1);
    }
    if lower == "subtitle" || trimmed == "副标题" || trimmed == "副標題" {
        return Some(2);
    }
    if let Some(rest) = lower.strip_prefix("heading")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    for prefix in ["标题", "標題"] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && let Ok(lvl) = rest.trim().parse::<u8>()
            && (1..=9).contains(&lvl)
        {
            return Some(lvl);
        }
    }
    None
}

#[derive(Default)]
struct RawStyleEntry {
    name: Option<String>,
    outline_lvl: Option<Option<u8>>,
    based_on: Option<String>,
}

#[derive(Default)]
pub(crate) struct StylesMeta {
    pub(crate) heading_levels: HashMap<String, u8>,
    pub(crate) demoted_styles: HashSet<String>,
    pub(crate) caption_styles: HashSet<String>,
    pub(crate) bib_styles: HashSet<String>,
}

fn is_caption_style_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.contains("caption")
        || trimmed.contains("题注")
        || trimmed.contains("图题")
        || trimmed.contains("表题")
        || trimmed.contains("图注")
        || trimmed.contains("表注")
}

pub(crate) fn parse_styles_meta(styles_xml: &str) -> StylesMeta {
    let mut entries: HashMap<String, RawStyleEntry> = HashMap::new();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut cur_id: Option<String> = None;
    let mut cur_entry = RawStyleEntry::default();
    let mut style_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut rpr_depth = 0usize;
    let mut fallback_depth = 0usize;

    let parse_outline_attr = |e: &quick_xml::events::BytesStart<'_>| -> Option<Option<u8>> {
        for a in e.attributes().flatten() {
            if a.key.as_ref() == "w:val"
                && let Ok(v) = wordx_span::decode_attr_lossy(&a).trim().parse::<u8>()
            {
                return if v <= 8 {
                    Some(Some(v + 1))
                } else {
                    Some(None)
                };
            }
        }
        None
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
                    "w:style" if cur_id.is_none() => {
                        let mut is_para = true;
                        let mut style_id = None;
                        for a in e.attributes().flatten() {
                            match a.key.as_ref() {
                                "w:type" => {
                                    is_para = wordx_span::decode_attr_lossy(&a) == "paragraph"
                                }
                                "w:styleId" => style_id = Some(wordx_span::decode_attr_lossy(&a)),
                                _ => {}
                            }
                        }
                        if is_para {
                            cur_id = style_id;
                            cur_entry = RawStyleEntry::default();
                            style_depth = 1;
                            ppr_depth = 0;
                            ppr_change_depth = 0;
                            rpr_depth = 0;
                        } else {
                            cur_id = None;
                        }
                    }
                    _ if cur_id.is_some() => {
                        style_depth += 1;
                        match qn.as_ref() {
                            "w:pPr" if style_depth == 2 => ppr_depth = 1,
                            "w:pPr" if ppr_depth > 0 => ppr_depth += 1,
                            "w:pPrChange" if ppr_depth > 0 => ppr_change_depth += 1,
                            "w:rPr" if style_depth == 2 => rpr_depth = 1,
                            "w:rPr" if rpr_depth > 0 => rpr_depth += 1,
                            "w:name" if style_depth == 2 => {
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "w:val" {
                                        cur_entry.name = Some(wordx_span::decode_attr_lossy(&a));
                                    }
                                }
                            }
                            "w:basedOn" if style_depth == 2 => {
                                for a in e.attributes().flatten() {
                                    if a.key.as_ref() == "w:val" {
                                        cur_entry.based_on =
                                            Some(wordx_span::decode_attr_lossy(&a));
                                    }
                                }
                            }
                            "w:outlineLvl"
                                if ppr_depth == 1 && ppr_change_depth == 0 && rpr_depth == 0 =>
                            {
                                if let Some(lvl) = parse_outline_attr(e) {
                                    cur_entry.outline_lvl = Some(lvl);
                                }
                            }
                            _ => {}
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
                if cur_id.is_none() && qn.as_ref() == "w:style" {
                    let mut is_para = true;
                    let mut style_id = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            "w:type" => is_para = wordx_span::decode_attr_lossy(&a) == "paragraph",
                            "w:styleId" => style_id = Some(wordx_span::decode_attr_lossy(&a)),
                            _ => {}
                        }
                    }
                    if is_para && let Some(id) = style_id {
                        entries.insert(id, RawStyleEntry::default());
                    }
                } else if cur_id.is_some() {
                    match qn.as_ref() {
                        "w:name" if style_depth == 1 => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:val" {
                                    cur_entry.name = Some(wordx_span::decode_attr_lossy(&a));
                                }
                            }
                        }
                        "w:basedOn" if style_depth == 1 => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == "w:val" {
                                    cur_entry.based_on = Some(wordx_span::decode_attr_lossy(&a));
                                }
                            }
                        }
                        "w:outlineLvl"
                            if ppr_depth == 1 && ppr_change_depth == 0 && rpr_depth == 0 =>
                        {
                            if let Some(lvl) = parse_outline_attr(e) {
                                cur_entry.outline_lvl = Some(lvl);
                            }
                        }
                        _ => {}
                    }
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
                if cur_id.is_some() {
                    match qn.as_ref() {
                        "w:pPrChange" if ppr_change_depth > 0 => ppr_change_depth -= 1,
                        "w:pPr" if ppr_depth > 0 => ppr_depth -= 1,
                        "w:rPr" if rpr_depth > 0 => rpr_depth -= 1,
                        "w:style" if style_depth == 1 => {
                            if let Some(id) = cur_id.take() {
                                entries.insert(id, std::mem::take(&mut cur_entry));
                            }
                            style_depth = 0;
                            continue;
                        }
                        _ => {}
                    }
                    style_depth = style_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    let mut meta = StylesMeta::default();
    for id in entries.keys() {
        let mut heading_lvl: Option<u8> = None;
        let mut heading_done = false;
        let mut demoted = false;
        let mut is_caption = false;
        let mut is_bib = false;
        let mut cur: &str = id;
        let mut visited = HashSet::new();

        for _ in 0..32 {
            if !visited.insert(cur) {
                break;
            }
            let Some(entry) = entries.get(cur) else {
                if !heading_done {
                    heading_lvl = infer_heading_level_from_name(cur);
                }
                if is_caption_style_name(cur) {
                    is_caption = true;
                }
                if crate::lint::is_reference_or_bibliography_style_name(cur) {
                    is_bib = true;
                }
                break;
            };

            if !heading_done {
                match entry.outline_lvl {
                    Some(Some(lvl)) => {
                        heading_lvl = Some(lvl);
                        heading_done = true;
                    }
                    Some(None) => {
                        heading_lvl = None;
                        heading_done = true;
                        demoted = true;
                    }
                    None => {
                        if let Some(lvl) = entry
                            .name
                            .as_deref()
                            .and_then(infer_heading_level_from_name)
                            .or_else(|| infer_heading_level_from_name(cur))
                        {
                            heading_lvl = Some(lvl);
                            heading_done = true;
                        }
                    }
                }
            }
            if !is_caption
                && (is_caption_style_name(cur)
                    || entry.name.as_deref().is_some_and(is_caption_style_name))
            {
                is_caption = true;
            }
            if !is_bib
                && (crate::lint::is_reference_or_bibliography_style_name(cur)
                    || entry
                        .name
                        .as_deref()
                        .is_some_and(crate::lint::is_reference_or_bibliography_style_name))
            {
                is_bib = true;
            }
            if heading_done && is_caption && is_bib {
                break;
            }
            match entry.based_on.as_deref() {
                Some(parent) => cur = parent,
                None => break,
            }
        }

        if let Some(lvl) = heading_lvl {
            meta.heading_levels.insert(id.clone(), lvl);
        } else if demoted {
            meta.demoted_styles.insert(id.clone());
        }
        if is_caption {
            meta.caption_styles.insert(id.clone());
        }
        if is_bib {
            meta.bib_styles.insert(id.clone());
        }
    }

    meta
}

/// Parses `word/styles.xml` into a map of paragraph `w:styleId -> 1-based heading level`.
pub fn parse_styles_heading_levels(styles_xml: &str) -> HashMap<String, u8> {
    parse_styles_meta(styles_xml).heading_levels
}

/// Returns `Some(Some(1..=9))` if `<w:outlineLvl w:val="0..=8"/>` is set on `<w:pPr>`,
/// `Some(None)` if explicitly suppressed (`w:val="9"` or higher), or `None` if absent.
pub(crate) fn extract_inline_outline_lvl_override(para_xml: &str) -> Option<Option<u8>> {
    if !para_xml.contains("outlineLvl") {
        return None;
    }
    let mut reader = Reader::from_str(para_xml);
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut del_depth = 0usize;
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut sect_pr_change_depth = 0usize;

    let parse_lvl = |e: &quick_xml::events::BytesStart<'_>| -> Option<Option<u8>> {
        for a in e.attributes().flatten() {
            if matches!(a.key.as_ref(), "w:val" | "val")
                && let Ok(v) = wordx_span::decode_attr_lossy(&a).trim().parse::<u8>()
            {
                return if v <= 8 {
                    Some(Some(v + 1))
                } else {
                    Some(None)
                };
            }
        }
        None
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                "w:txbxContent" if fallback_depth == 0 => txbx_depth += 1,
                "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => del_depth += 1,
                "w:pPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    ppr_change_depth += 1;
                }
                "w:sectPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    sect_pr_change_depth += 1;
                }
                _ if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || ppr_change_depth > 0
                    || sect_pr_change_depth > 0 => {}
                "w:p" => p_depth += 1,
                "w:pPr" if p_depth == 1 => ppr_depth += 1,
                "w:outlineLvl" if p_depth == 1 && ppr_depth == 1 => {
                    if let Some(res) = parse_lvl(e) {
                        return Some(res);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && ppr_change_depth == 0
                    && sect_pr_change_depth == 0
                    && p_depth == 1
                    && ppr_depth == 1
                    && e.name().as_ref() == "w:outlineLvl" =>
            {
                if let Some(res) = parse_lvl(e) {
                    return Some(res);
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                "w:txbxContent" if fallback_depth == 0 => {
                    txbx_depth = txbx_depth.saturating_sub(1);
                }
                "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => {
                    del_depth = del_depth.saturating_sub(1);
                }
                "w:pPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    ppr_change_depth = ppr_change_depth.saturating_sub(1);
                }
                "w:sectPrChange" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                    sect_pr_change_depth = sect_pr_change_depth.saturating_sub(1);
                }
                _ if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || ppr_change_depth > 0
                    || sect_pr_change_depth > 0 => {}
                "w:pPr" if p_depth == 1 && ppr_depth > 0 => {
                    ppr_depth -= 1;
                    if ppr_depth == 0 {
                        break;
                    }
                }
                "w:p" => p_depth = p_depth.saturating_sub(1),
                _ => {}
            },
            _ => {}
        }
    }
    None
}

/// Extracts an inline `<w:outlineLvl w:val="..."/>` (converted to 1-based level) from `<w:pPr>`.
pub fn extract_inline_outline_lvl(para_xml: &str) -> Option<u8> {
    extract_inline_outline_lvl_override(para_xml).flatten()
}

fn extract_raw_headings(
    doc_xml: &str,
    styles_meta: &StylesMeta,
    index: &DocumentIndex,
) -> Vec<(usize, u8, String)> {
    let mut raw_headings = Vec::new();
    for p in &index.paragraphs {
        let lvl = match extract_inline_outline_lvl_override(p.span.slice(doc_xml)) {
            Some(Some(lvl)) => Some(lvl),
            Some(None) => None,
            None => p.style.as_deref().and_then(|st| {
                styles_meta.heading_levels.get(st).copied().or_else(|| {
                    if styles_meta.demoted_styles.contains(st) {
                        None
                    } else {
                        infer_heading_level_from_name(st)
                    }
                })
            }),
        };
        let Some(level) = lvl else {
            continue;
        };
        let title = p.final_text.trim().to_string();
        if title.is_empty() {
            continue;
        }
        raw_headings.push((p.index, level, title));
    }
    raw_headings
}

fn build_resolved_section_spans(
    raw_headings: &[(usize, u8, String)],
    para_count: usize,
) -> Vec<ResolvedSectionSpan> {
    if para_count == 0 || raw_headings.is_empty() {
        return Vec::new();
    }
    let last_p_idx = para_count - 1;
    let mut out = Vec::with_capacity(raw_headings.len());
    for (i, (h_idx, level, title)) in raw_headings.iter().enumerate() {
        let mut end_idx = last_p_idx;
        for (next_idx, next_level, _) in &raw_headings[i + 1..] {
            if *next_level <= *level {
                end_idx = next_idx.saturating_sub(1);
                break;
            }
        }
        out.push(ResolvedSectionSpan {
            title: title.clone(),
            level: *level,
            heading_para_idx: *h_idx,
            start_para_idx: *h_idx,
            end_para_idx_inclusive: end_idx.max(*h_idx),
        });
    }
    out
}

/// Resolves all headings in `index` into hierarchical [`ResolvedSectionSpan`] intervals.
///
/// Each heading's `end_para_idx_inclusive` extends until the paragraph immediately preceding
/// the next heading of equal or higher importance (`next.level <= current.level`), or the end
/// of the document.
pub fn resolve_document_section_spans(
    doc_xml: &str,
    styles_xml: Option<&str>,
    index: &DocumentIndex,
) -> Vec<ResolvedSectionSpan> {
    let styles_meta = styles_xml.map(parse_styles_meta).unwrap_or_default();
    let raw_headings = extract_raw_headings(doc_xml, &styles_meta, index);
    build_resolved_section_spans(&raw_headings, index.paragraphs.len())
}

fn format_heading_list(spans: &[&ResolvedSectionSpan]) -> String {
    const LIMIT: usize = 6;
    let mut items: Vec<String> = spans
        .iter()
        .take(LIMIT)
        .map(|s| format!("'{}'", s.title))
        .collect();
    if spans.len() > LIMIT {
        items.push(format!("... (+{} more)", spans.len() - LIMIT));
    }
    items.join(", ")
}

fn resolve_section_from_spans(
    spans: &[ResolvedSectionSpan],
    heading_query: &str,
) -> Result<(usize, usize, ResolvedSectionSpan), ReviewError> {
    let query = heading_query.trim();
    if query.is_empty() {
        return Err(ReviewError::Edit(
            "section heading query cannot be empty".to_string(),
        ));
    }
    if spans.is_empty() {
        return Err(ReviewError::Edit(format!(
            "section '{query}' not found: document contains no headings"
        )));
    }

    let query_lower = query.to_lowercase();
    let tiers: [Vec<&ResolvedSectionSpan>; 4] = [
        spans.iter().filter(|s| s.title == query).collect(),
        spans
            .iter()
            .filter(|s| s.title.to_lowercase() == query_lower)
            .collect(),
        spans
            .iter()
            .filter(|s| s.title.to_lowercase().starts_with(&query_lower))
            .collect(),
        spans
            .iter()
            .filter(|s| s.title.to_lowercase().contains(&query_lower))
            .collect(),
    ];

    for matches in tiers {
        if matches.len() == 1 {
            let s = matches[0].clone();
            return Ok((s.start_para_idx, s.end_para_idx_inclusive, s));
        }
        if matches.len() > 1 {
            return Err(ReviewError::Edit(format!(
                "ambiguous section heading '{query}': matches {} headings ({})",
                matches.len(),
                format_heading_list(&matches)
            )));
        }
    }

    let all_refs: Vec<&ResolvedSectionSpan> = spans.iter().collect();
    Err(ReviewError::Edit(format!(
        "section '{query}' not found; available headings: {}",
        format_heading_list(&all_refs)
    )))
}

/// Resolves a heading query to its `(start_para_idx, end_para_idx_inclusive, ResolvedSectionSpan)`.
///
/// Matching order: exact match, case-insensitive exact match, unique case-insensitive prefix,
/// then unique case-insensitive substring. Returns a descriptive [`ReviewError`] if missing or
/// ambiguous.
pub fn resolve_section_para_range(
    doc_xml: &str,
    styles_xml: Option<&str>,
    index: &DocumentIndex,
    heading_query: &str,
) -> Result<(usize, usize, ResolvedSectionSpan), ReviewError> {
    let spans = resolve_document_section_spans(doc_xml, styles_xml, index);
    resolve_section_from_spans(&spans, heading_query)
}

#[inline]
fn view_text(p: &ParagraphSpan, view: StatsView) -> &str {
    match view {
        StatsView::Final => &p.final_text,
        StatsView::Original => &p.original_text,
    }
}

fn leading_section_num_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:(?:\d+(?:\.\d+)*|[IVX]+|[A-Z])\.\s+|\d+(?:\.\d+)*\s+)").ok())
        .as_ref()
}

fn normalize_section_heading(title: &str) -> String {
    let trimmed = title.trim();
    let stripped = match leading_section_num_regex() {
        Some(re) => re.replace(trimmed, "").into_owned(),
        None => trimmed.to_string(),
    };
    stripped
        .trim()
        .trim_end_matches([':', '：', '.', '。', '-', '–', '—'])
        .trim()
        .to_lowercase()
}

fn is_references_section_title(title: &str) -> bool {
    let norm = normalize_section_heading(title);
    matches!(
        norm.as_str(),
        "references" | "bibliography" | "参考文献" | "works cited" | "literature cited"
    )
}

fn is_non_main_body_section_title(title: &str) -> bool {
    let norm = normalize_section_heading(title);
    if matches!(
        norm.as_str(),
        "abstract"
            | "摘要"
            | "methods"
            | "online methods"
            | "materials and methods"
            | "methods and materials"
            | "acknowledgments"
            | "acknowledgements"
            | "acknowledgment"
            | "acknowledgement"
            | "致谢"
            | "鸣谢"
            | "references"
            | "bibliography"
            | "参考文献"
            | "works cited"
            | "literature cited"
            | "author contributions"
            | "author contribution"
            | "authors' contributions"
            | "competing interests"
            | "competing interest"
            | "competing financial interests"
            | "conflict of interest"
            | "conflicts of interest"
            | "declaration of competing interest"
            | "declarations of competing interest"
            | "data availability"
            | "data availability statement"
            | "data and code availability"
            | "code availability"
            | "code availability statement"
            | "extended data"
            | "extended data figures"
            | "extended data tables"
            | "extended data figures and tables"
            | "extended data figure legends"
            | "supplementary information"
            | "supplementary material"
            | "supplementary materials"
            | "supporting information"
            | "supplementary text"
            | "supplementary methods"
            | "supplementary notes"
            | "supplementary figures"
            | "supplementary tables"
            | "appendix"
            | "appendices"
            | "附录"
            | "附錄"
    ) {
        return true;
    }

    const PREFIX_STEMS: &[&str] = &[
        "appendix",
        "extended data",
        "supplementary information",
        "supplementary material",
        "supplementary materials",
        "supporting information",
        "acknowledgments",
        "acknowledgements",
        "data availability",
        "code availability",
        "author contributions",
        "competing interests",
        "附录",
        "附錄",
    ];
    if PREFIX_STEMS.iter().any(|stem| {
        norm.strip_prefix(stem).is_some_and(|rest| {
            rest.is_empty()
                || rest.starts_with(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '：' | '-' | '–' | '—' | '(' | '（')
                })
        })
    }) {
        return true;
    }

    static APPENDIX_COMPACT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = APPENDIX_COMPACT_RE
        .get_or_init(|| {
            Regex::new(r"^(?:appendix\s*[a-z0-9]+|(?:附录|附錄)\s*[a-z0-9一二三四五六七八九十]+)\b")
                .ok()
        })
        .as_ref()
    else {
        return false;
    };
    re.is_match(&norm)
}

fn caption_subfig_punct_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?:extended\s+data|supplementary)\s+)?(?:fig(?:ure)?\.?|table)\s*(?:[Ss]\d+|\d+(?:[.\-–]\d+)?)[a-z]\s*[|.:：—–]",
        )
        .ok()
    })
    .as_ref()
}

fn caption_lead_prose_check_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?:extended\s+data|supplementary)\s+)?(?:fig(?:ure)?\.?|table)\s*(?:[Ss]\d+|\d+(?:[.\-–]\d+)?)\s+([a-zA-Z]+)\b",
        )
        .ok()
    })
    .as_ref()
}

fn is_caption_paragraph(p: &ParagraphSpan, text: &str, styles_meta: &StylesMeta) -> bool {
    if let Some(st) = p.style.as_deref()
        && (styles_meta.caption_styles.contains(st) || is_caption_style_name(st))
    {
        return true;
    }
    let clean = text.trim_start_matches(['\u{FEFF}', '\u{200B}']).trim();
    if clean.is_empty() {
        return false;
    }
    if caption_subfig_punct_regex().is_some_and(|re| re.is_match(clean)) {
        return true;
    }
    if !crate::lint::is_standalone_caption_text(clean) {
        return false;
    }
    // Guard against uppercase prose starters such as "Figure 1 Shows ...".
    if let Some(caps) = caption_lead_prose_check_regex().and_then(|re| re.captures(clean))
        && let Some(word) = caps.get(1)
        && crate::lint::is_caption_prose_starter(&word.as_str().to_ascii_lowercase())
    {
        return false;
    }
    true
}

fn mark_bib_field_paras(
    doc_xml: &str,
    index: &DocumentIndex,
    citations: &[DetectedCitation],
    excluded_mask: &mut [bool],
    scope_start: usize,
    scope_end: usize,
) {
    let mark_para = |pi: usize, mask: &mut [bool]| {
        if pi >= scope_start && pi <= scope_end && pi < mask.len() {
            mask[pi] = true;
        }
    };

    for c in citations {
        let is_bib = matches!(
            c.kind,
            CitationKind::ZoteroBibl | CitationKind::EndNoteReflist | CitationKind::NoteExpressBib
        ) || (c.kind == CitationKind::WordBuiltIn
            && c.field_index
                .and_then(|fi| index.fields.get(fi))
                .is_some_and(|f| {
                    let instr = f.instr_text.trim();
                    instr == "BIBLIOGRAPHY" || instr.starts_with("BIBLIOGRAPHY ")
                }));
        if !is_bib {
            continue;
        }
        if let Some(fi) = c.field_index
            && let Some(field) = index.fields.get(fi)
        {
            match (field.para_idx, field.end_para_idx) {
                (Some(s), Some(e)) if s <= e => {
                    for pi in s..=e {
                        mark_para(pi, excluded_mask);
                    }
                    continue;
                }
                (Some(s), _) => {
                    mark_para(s, excluded_mask);
                    continue;
                }
                _ => {}
            }
        }
        if let Some(pi) = c.para_idx {
            mark_para(pi, excluded_mask);
        } else {
            for p in &index.paragraphs[scope_start..=scope_end] {
                if p.span.start < c.span.end && c.span.start < p.span.end {
                    mark_para(p.index, excluded_mask);
                }
            }
        }
    }

    for pi in crate::lint::collect_bibliography_field_para_indices(index) {
        mark_para(pi, excluded_mask);
    }

    for p in &index.paragraphs[scope_start..=scope_end] {
        if !excluded_mask[p.index] && p.span.slice(doc_xml).contains("ADDIN ZOTERO_BIBL") {
            excluded_mask[p.index] = true;
        }
    }
}

fn citation_in_included_paras(
    c: &DetectedCitation,
    index: &DocumentIndex,
    included_mask: &[bool],
) -> bool {
    if let Some(pi) = c.para_idx {
        return included_mask.get(pi).copied().unwrap_or(false);
    }
    index.paragraphs.iter().any(|p| {
        included_mask.get(p.index).copied().unwrap_or(false)
            && p.span.start < c.span.end
            && c.span.start < p.span.end
    })
}

fn compute_slice_section_stats_filtered(
    heading: String,
    level: u8,
    start_p_idx: usize,
    end_p_idx: usize,
    idx: &DocumentIndex,
    view: StatsView,
    exclude_tables: bool,
    excluded_mask: &[bool],
) -> SectionStats {
    let slice = if idx.paragraphs.is_empty() || start_p_idx > end_p_idx {
        &[][..]
    } else {
        &idx.paragraphs[start_p_idx..=end_p_idx.min(idx.paragraphs.len() - 1)]
    };

    let mut m = TextMetrics::default();
    let mut paragraphs = 0usize;
    let mut non_empty_paragraphs = 0usize;
    let mut seen_tables = BTreeSet::new();
    let mut figures = 0usize;

    for p in slice {
        if excluded_mask.get(p.index).copied().unwrap_or(false) {
            continue;
        }
        if let Some(ti) = p.table_idx {
            seen_tables.insert(ti);
        }
        if p.has_drawings {
            figures += 1;
        }
        if exclude_tables && p.in_table {
            continue;
        }
        paragraphs += 1;
        let text = view_text(p, view);
        if !text.trim().is_empty() {
            non_empty_paragraphs += 1;
        }
        m.add_assign(count_text_metrics(text));
    }

    SectionStats {
        heading,
        level,
        start_p_idx,
        end_p_idx,
        en_words: m.en_words,
        cjk_chars: m.cjk_chars,
        total_words_equivalent: m.en_words + m.cjk_chars,
        chars_no_spaces: m.chars_no_spaces,
        chars_with_spaces: m.chars_with_spaces,
        paragraphs,
        non_empty_paragraphs,
        tables: seen_tables.len(),
        figures,
    }
}

fn compute_stats_internal(
    doc_xml: &str,
    styles_xml: Option<&str>,
    footnotes_xml: Option<&str>,
    endnotes_xml: Option<&str>,
    opts: &StatsOptions,
    filter: &StatsFilterOptions,
) -> Result<FilteredStatsReport, ReviewError> {
    let idx = DocumentIndex::parse(doc_xml)?;
    let styles_meta = styles_xml.map(parse_styles_meta).unwrap_or_default();
    let effective_view = if filter.view != StatsView::Final {
        filter.view
    } else {
        opts.view
    };

    let raw_headings = extract_raw_headings(doc_xml, &styles_meta, &idx);
    let section_spans = build_resolved_section_spans(&raw_headings, idx.paragraphs.len());

    let active_span = match filter.section.as_deref() {
        Some(query) => Some(resolve_section_from_spans(&section_spans, query)?),
        None => None,
    };
    let active_section = active_span.as_ref().map(|(_, _, s)| s.title.clone());

    let citations = detect_citations(doc_xml, &idx);
    let fn_items = match footnotes_xml {
        Some(xml) => list_notes(xml, doc_xml, NoteKind::Footnote)?,
        None => Vec::new(),
    };
    let en_items = match endnotes_xml {
        Some(xml) => list_notes(xml, doc_xml, NoteKind::Endnote)?,
        None => Vec::new(),
    };

    if idx.paragraphs.is_empty() {
        let mut m = TextMetrics::default();
        if opts.include_footnotes && active_span.is_none() {
            for item in fn_items.iter().chain(en_items.iter()) {
                m.add_assign(count_text_metrics(&item.text));
            }
        }
        let total_words_equivalent = m.en_words + m.cjk_chars;
        let raw_minutes = m.en_words as f64 / 200.0 + m.cjk_chars as f64 / 300.0;
        return Ok(FilteredStatsReport {
            report: DocStatsReport {
                en_words: m.en_words,
                cjk_chars: m.cjk_chars,
                total_words_equivalent,
                chars_no_spaces: m.chars_no_spaces,
                chars_with_spaces: m.chars_with_spaces,
                paragraphs: 0,
                non_empty_paragraphs: 0,
                tables: 0,
                figures: 0,
                equations: 0,
                citations: 0,
                footnotes: fn_items.len(),
                endnotes: en_items.len(),
                reading_time_minutes: (raw_minutes * 100.0).round() / 100.0,
                sections: Vec::new(),
            },
            excluded_paragraphs: 0,
            excluded_words: 0,
            excluded_sections_matched: Vec::new(),
            active_section,
        });
    }

    let (scope_start, scope_end) = match &active_span {
        Some((s, e, _)) => (*s, (*e).min(idx.paragraphs.len() - 1)),
        None => (0, idx.paragraphs.len() - 1),
    };

    let exclude_refs_eff = filter.body_only || filter.exclude_refs;
    let exclude_captions_eff = filter.body_only || filter.exclude_captions;
    let custom_excludes: Vec<String> = filter
        .exclude_sections
        .iter()
        .flat_map(|entry| entry.split(','))
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut excluded_mask = vec![false; idx.paragraphs.len()];
    let mut excluded_sections_matched = Vec::new();
    let mut seen_matched_headings = HashSet::new();

    for span in &section_spans {
        if span.end_para_idx_inclusive < scope_start || span.start_para_idx > scope_end {
            continue;
        }
        let is_active_root = active_span
            .as_ref()
            .is_some_and(|(_, _, act)| act.heading_para_idx == span.heading_para_idx);
        let title_lower = span.title.to_lowercase();
        let matched_custom = !custom_excludes.is_empty()
            && custom_excludes
                .iter()
                .any(|pat| title_lower.contains(pat.as_str()));
        let matched_refs = exclude_refs_eff && is_references_section_title(&span.title);
        let matched_body =
            filter.body_only && !is_active_root && is_non_main_body_section_title(&span.title);

        if matched_custom || matched_refs || matched_body {
            let s = span.start_para_idx.max(scope_start);
            let e = span.end_para_idx_inclusive.min(scope_end);
            for slot in &mut excluded_mask[s..=e] {
                *slot = true;
            }
            if seen_matched_headings.insert(span.heading_para_idx) {
                excluded_sections_matched.push(span.title.clone());
            }
        }
    }

    if exclude_refs_eff {
        mark_bib_field_paras(
            doc_xml,
            &idx,
            &citations,
            &mut excluded_mask,
            scope_start,
            scope_end,
        );
        for p in &idx.paragraphs[scope_start..=scope_end] {
            if !excluded_mask[p.index]
                && let Some(st) = p.style.as_deref()
                && (styles_meta.bib_styles.contains(st)
                    || crate::lint::is_reference_or_bibliography_style_name(st))
            {
                excluded_mask[p.index] = true;
            }
        }
    }

    if exclude_captions_eff {
        for p in &idx.paragraphs[scope_start..=scope_end] {
            if !excluded_mask[p.index] {
                let text = view_text(p, effective_view);
                if is_caption_paragraph(p, text, &styles_meta) {
                    excluded_mask[p.index] = true;
                }
            }
        }
    }

    let mut m = TextMetrics::default();
    let mut paragraphs = 0usize;
    let mut non_empty_paragraphs = 0usize;
    let mut excluded_paragraphs = 0usize;
    let mut excluded_words = 0usize;
    let mut seen_tables = BTreeSet::new();
    let mut figures_in_scope = 0usize;
    let mut included_mask = vec![false; idx.paragraphs.len()];

    for p in &idx.paragraphs[scope_start..=scope_end] {
        let is_excluded = excluded_mask[p.index];
        if !is_excluded {
            if let Some(ti) = p.table_idx {
                seen_tables.insert(ti);
            }
            if p.has_drawings {
                figures_in_scope += 1;
            }
        }
        if opts.exclude_tables && p.in_table {
            continue;
        }
        let text = view_text(p, effective_view);
        if is_excluded {
            excluded_paragraphs += 1;
            let pm = count_text_metrics(text);
            excluded_words += pm.en_words + pm.cjk_chars;
            continue;
        }
        included_mask[p.index] = true;
        paragraphs += 1;
        if !text.trim().is_empty() {
            non_empty_paragraphs += 1;
        }
        m.add_assign(count_text_metrics(text));
    }

    let is_scoped_or_filtered = active_span.is_some() || excluded_paragraphs > 0;

    let mut footnotes_count = 0usize;
    let mut endnotes_count = 0usize;
    for item in &fn_items {
        let in_scope = match item.para_idx {
            Some(pi) => included_mask.get(pi).copied().unwrap_or(false),
            None => !is_scoped_or_filtered,
        };
        if in_scope {
            footnotes_count += 1;
            if opts.include_footnotes {
                m.add_assign(count_text_metrics(&item.text));
            }
        }
    }
    for item in &en_items {
        let in_scope = match item.para_idx {
            Some(pi) => included_mask.get(pi).copied().unwrap_or(false),
            None => !is_scoped_or_filtered,
        };
        if in_scope {
            endnotes_count += 1;
            if opts.include_footnotes {
                m.add_assign(count_text_metrics(&item.text));
            }
        }
    }

    let sections = if opts.by_section {
        let last_p_idx = idx.paragraphs.len() - 1;
        let mut out = Vec::new();
        if raw_headings.is_empty() {
            if excluded_mask[scope_start..=scope_end].iter().any(|&ex| !ex) {
                out.push(compute_slice_section_stats_filtered(
                    "(Document)".to_string(),
                    0,
                    scope_start,
                    scope_end,
                    &idx,
                    effective_view,
                    opts.exclude_tables,
                    &excluded_mask,
                ));
            }
        } else {
            let first_h = raw_headings[0].0;
            if active_span.is_none() && first_h > 0 {
                let pre = compute_slice_section_stats_filtered(
                    "(Preamble)".to_string(),
                    0,
                    0,
                    first_h - 1,
                    &idx,
                    effective_view,
                    opts.exclude_tables,
                    &excluded_mask,
                );
                if pre.total_words_equivalent > 0 || pre.tables > 0 || pre.figures > 0 {
                    out.push(pre);
                }
            }
            for (i, (start, level, title)) in raw_headings.iter().enumerate() {
                let end = raw_headings
                    .get(i + 1)
                    .map(|(next_start, _, _)| next_start.saturating_sub(1))
                    .unwrap_or(last_p_idx)
                    .max(*start);
                if end < scope_start || *start > scope_end {
                    continue;
                }
                let cs = (*start).max(scope_start);
                let ce = end.min(scope_end);
                if excluded_mask[cs..=ce].iter().all(|&ex| ex) {
                    continue;
                }
                out.push(compute_slice_section_stats_filtered(
                    title.clone(),
                    *level,
                    cs,
                    ce,
                    &idx,
                    effective_view,
                    opts.exclude_tables,
                    &excluded_mask,
                ));
            }
        }
        out
    } else {
        Vec::new()
    };

    let (tables, figures, equations, citations_count) = if !is_scoped_or_filtered {
        (
            idx.tables.len(),
            idx.drawing_count,
            idx.math_spans.len(),
            citations.len(),
        )
    } else {
        let eq_count = idx
            .math_spans
            .iter()
            .filter(|ms| {
                ms.para_idx
                    .is_some_and(|pi| pi >= scope_start && pi <= scope_end && !excluded_mask[pi])
            })
            .count();
        let cit_count = citations
            .iter()
            .filter(|c| citation_in_included_paras(c, &idx, &included_mask))
            .count();
        (seen_tables.len(), figures_in_scope, eq_count, cit_count)
    };

    let total_words_equivalent = m.en_words + m.cjk_chars;
    let raw_minutes = m.en_words as f64 / 200.0 + m.cjk_chars as f64 / 300.0;
    let reading_time_minutes = (raw_minutes * 100.0).round() / 100.0;

    Ok(FilteredStatsReport {
        report: DocStatsReport {
            en_words: m.en_words,
            cjk_chars: m.cjk_chars,
            total_words_equivalent,
            chars_no_spaces: m.chars_no_spaces,
            chars_with_spaces: m.chars_with_spaces,
            paragraphs,
            non_empty_paragraphs,
            tables,
            figures,
            equations,
            citations: citations_count,
            footnotes: footnotes_count,
            endnotes: endnotes_count,
            reading_time_minutes,
            sections,
        },
        excluded_paragraphs,
        excluded_words,
        excluded_sections_matched,
        active_section,
    })
}

/// Computes EN/CJK word counts, character counts, reading time, structural counts, and
/// optional per-section breakdowns in a single pass over `DocumentIndex`.
pub fn compute_document_stats(
    doc_xml: &str,
    styles_xml: Option<&str>,
    footnotes_xml: Option<&str>,
    endnotes_xml: Option<&str>,
    opts: &StatsOptions,
) -> Result<DocStatsReport, ReviewError> {
    let filter = StatsFilterOptions {
        view: opts.view,
        ..StatsFilterOptions::default()
    };
    Ok(compute_stats_internal(
        doc_xml,
        styles_xml,
        footnotes_xml,
        endnotes_xml,
        opts,
        &filter,
    )?
    .report)
}

/// Computes section-aware and body-only filtered document statistics alongside exclusion counts.
pub fn compute_document_stats_filtered(
    doc_xml: &str,
    styles_xml: Option<&str>,
    footnotes_xml: Option<&str>,
    endnotes_xml: Option<&str>,
    opts: &StatsOptions,
    filter: &StatsFilterOptions,
) -> Result<FilteredStatsReport, ReviewError> {
    compute_stats_internal(
        doc_xml,
        styles_xml,
        footnotes_xml,
        endnotes_xml,
        opts,
        filter,
    )
}

/// Updates `<Words>`, `<Characters>`, `<CharactersWithSpaces>`, and `<Paragraphs>` inside
/// `docProps/app.xml` via `PatchSet` (or synthesizes a valid `app.xml` if `None`).
pub fn sync_app_xml_stats(app_xml: Option<&str>, stats: &DocStatsReport) -> String {
    let targets = [
        ("Words", stats.total_words_equivalent.to_string()),
        ("Characters", stats.chars_no_spaces.to_string()),
        ("CharactersWithSpaces", stats.chars_with_spaces.to_string()),
        ("Paragraphs", stats.paragraphs.to_string()),
    ];

    let Some(xml) = app_xml else {
        let mut inner = String::new();
        for (tag, val) in &targets {
            inner.push_str(&format!("<{tag}>{val}</{tag}>"));
        }
        return format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">{inner}</Properties>"#
        );
    };

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut seen = [false; 4];
    let mut active: Option<(usize, usize)> = None;
    let mut close_props_offset: Option<usize> = None;
    let mut empty_props_span: Option<(ByteSpan, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let Ok(ev) = reader.read_event() else {
            return xml.to_string();
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) => {
                let local = e.local_name().as_ref().to_string();
                if local == "Properties" {
                    let qname = e.name().as_ref().to_string();
                    let raw = &xml[ev_start..ev_end];
                    let open = raw.trim_end().strip_suffix("/>").unwrap_or(raw);
                    empty_props_span = Some((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!("{open}>{{INNER}}</{qname}>"),
                    ));
                } else if let Some(idx) = targets.iter().position(|(t, _)| *t == local) {
                    let qname = e.name().as_ref().to_string();
                    let val = &targets[idx].1;
                    patches.replace(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!("<{qname}>{val}</{qname}>"),
                    );
                    seen[idx] = true;
                }
            }
            Event::Start(ref e) => {
                let local = e.local_name().as_ref().to_string();
                if let Some(idx) = targets.iter().position(|(t, _)| *t == local) {
                    active = Some((idx, ev_end));
                }
            }
            Event::End(ref e) => {
                let local = e.local_name().as_ref().to_string();
                if local == "Properties" {
                    close_props_offset = Some(ev_start);
                } else if let Some((idx, content_start)) = active {
                    if targets[idx].0 == local {
                        patches.replace(
                            ByteSpan {
                                start: content_start,
                                end: ev_start,
                            },
                            targets[idx].1.clone(),
                        );
                        seen[idx] = true;
                        active = None;
                    }
                }
            }
            _ => {}
        }
    }

    let mut missing_xml = String::new();
    for (idx, (tag, val)) in targets.iter().enumerate() {
        if !seen[idx] {
            missing_xml.push_str(&format!("<{tag}>{val}</{tag}>"));
        }
    }

    if let Some((span, template)) = empty_props_span {
        if !missing_xml.is_empty() {
            patches.replace(span, template.replace("{INNER}", &missing_xml));
        }
    } else if !missing_xml.is_empty()
        && let Some(off) = close_props_offset
    {
        patches.insert_at(off, missing_xml);
    }

    if patches.is_empty() {
        return xml.to_string();
    }
    patches.apply(xml).unwrap_or_else(|_| xml.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_english_pure_chinese_and_mixed_bilingual_without_double_counting() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Hello, state-of-the-art world! Don't stop.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>数值实验显著提升了自适应收敛性能。</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>在ModelA模式中评估</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let rep = compute_document_stats(doc, None, None, None, &StatsOptions::default()).unwrap();
        // P0: Hello(1) state-of-the-art(2) world(3) Don't(4) stop(5) -> 5
        // P1: 16 CJK ideographs (excluding trailing '。') -> 0 EN, 16 CJK
        // P2: "在"(1) + "ModelA"(1 EN) + "模式中评估"(5 CJK) -> 1 EN, 6 CJK
        assert_eq!(rep.en_words, 6);
        assert_eq!(rep.cjk_chars, 22);
        assert_eq!(rep.total_words_equivalent, 28);
        assert_eq!(rep.paragraphs, 3);
        assert_eq!(rep.non_empty_paragraphs, 3);
        assert!(rep.reading_time_minutes > 0.0);
    }

    #[test]
    fn respects_view_exclude_tables_include_footnotes_and_by_section() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText xml:space="preserve">old deleted phrase </w:delText></w:r></w:del><w:ins w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>new</w:t></w:r></w:ins><w:r><w:t xml:space="preserve"> text</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Table Cell Data</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Model setup</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let footnotes = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>"#,
            r#"<w:footnote w:id="1"><w:p><w:r><w:t>Footnote extra four words</w:t></w:r></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        );

        let final_all = compute_document_stats(
            doc,
            Some(styles),
            Some(footnotes),
            None,
            &StatsOptions {
                view: StatsView::Final,
                by_section: true,
                exclude_tables: false,
                include_footnotes: false,
            },
        )
        .unwrap();
        // Introduction(1) + new text(2) + Table Cell Data(3) + Methods(1) + Model setup(2) = 9
        assert_eq!(final_all.en_words, 9);
        assert_eq!(final_all.tables, 1);
        assert_eq!(final_all.figures, 1);
        assert_eq!(final_all.equations, 1);
        assert_eq!(final_all.footnotes, 1);
        assert_eq!(final_all.sections.len(), 2);
        assert_eq!(final_all.sections[0].heading, "Introduction");
        assert_eq!(final_all.sections[0].en_words, 6);
        assert_eq!(final_all.sections[0].tables, 1);
        assert_eq!(final_all.sections[1].heading, "Methods");
        assert_eq!(final_all.sections[1].en_words, 3);
        assert_eq!(final_all.sections[1].figures, 1);

        let orig_no_tbl_with_fn = compute_document_stats(
            doc,
            Some(styles),
            Some(footnotes),
            None,
            &StatsOptions {
                view: StatsView::Original,
                by_section: false,
                exclude_tables: true,
                include_footnotes: true,
            },
        )
        .unwrap();
        // Introduction(1) + old deleted phrase text(4) + Methods(1) + Model setup(2) + Footnote extra four words(4) = 12
        assert_eq!(orig_no_tbl_with_fn.en_words, 12);
    }

    #[test]
    fn sync_app_xml_stats_updates_existing_and_inserts_missing_tags() {
        let stats = DocStatsReport {
            en_words: 100,
            cjk_chars: 50,
            total_words_equivalent: 150,
            chars_no_spaces: 420,
            chars_with_spaces: 510,
            paragraphs: 12,
            ..Default::default()
        };

        let app = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
            r#"<Application>Microsoft Word</Application>"#,
            r#"<Words>1</Words><Paragraphs/>"#,
            r#"</Properties>"#,
        );
        let updated = sync_app_xml_stats(Some(app), &stats);
        assert!(updated.contains("<Words>150</Words>"));
        assert!(updated.contains("<Paragraphs>12</Paragraphs>"));
        assert!(updated.contains("<Characters>420</Characters>"));
        assert!(updated.contains("<CharactersWithSpaces>510</CharactersWithSpaces>"));
        assert!(updated.contains("<Application>Microsoft Word</Application>"));

        let created = sync_app_xml_stats(None, &stats);
        assert!(created.contains("<Words>150</Words>"));
        assert!(created.contains("<Characters>420</Characters>"));
        assert!(created.contains("<CharactersWithSpaces>510</CharactersWithSpaces>"));
        assert!(created.contains("<Paragraphs>12</Paragraphs>"));
    }

    #[test]
    fn resolves_hierarchical_section_spans_and_para_ranges() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="H2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CustomH1"><w:name w:val="Custom Heading"/><w:basedOn w:val="H1"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Intro paragraph.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="CustomH1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H2"/></w:pPr><w:r><w:t>Data Collection</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Sample details.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H2"/></w:pPr><w:r><w:t>Statistical Analysis</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Regression steps.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Results and Discussion</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Key findings.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let spans = resolve_document_section_spans(doc, Some(styles), &idx);
        assert_eq!(spans.len(), 5);

        // Introduction (P0..=P1)
        assert_eq!(spans[0].title, "Introduction");
        assert_eq!(spans[0].level, 1);
        assert_eq!(
            (spans[0].start_para_idx, spans[0].end_para_idx_inclusive),
            (0, 1)
        );

        // Methods (P2..=P6, includes both H2 subsections)
        assert_eq!(spans[1].title, "Methods");
        assert_eq!(spans[1].level, 1);
        assert_eq!(
            (spans[1].start_para_idx, spans[1].end_para_idx_inclusive),
            (2, 6)
        );

        // Data Collection (P3..=P4)
        assert_eq!(spans[2].title, "Data Collection");
        assert_eq!(spans[2].level, 2);
        assert_eq!(
            (spans[2].start_para_idx, spans[2].end_para_idx_inclusive),
            (3, 4)
        );

        // Exact, case-insensitive exact, prefix, and substring resolution
        assert_eq!(
            resolve_section_para_range(doc, Some(styles), &idx, "Methods")
                .unwrap()
                .0,
            2
        );
        assert_eq!(
            resolve_section_para_range(doc, Some(styles), &idx, "methods")
                .unwrap()
                .1,
            6
        );
        assert_eq!(
            resolve_section_para_range(doc, Some(styles), &idx, "Data")
                .unwrap()
                .2
                .title,
            "Data Collection"
        );
        assert_eq!(
            resolve_section_para_range(doc, Some(styles), &idx, "Discussion")
                .unwrap()
                .2
                .title,
            "Results and Discussion"
        );

        // Missing & ambiguous queries
        assert!(resolve_section_para_range(doc, Some(styles), &idx, "   ").is_err());
        assert!(resolve_section_para_range(doc, Some(styles), &idx, "Nonexistent").is_err());
        assert!(resolve_section_para_range(doc, Some(styles), &idx, "a").is_err());
    }

    #[test]
    fn filtered_stats_body_only_excludes_non_body_sections_refs_and_captions() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="H2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="CapStyle"><w:name w:val="caption"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // P0..=P1: Abstract (2 + 1 = 3 words)
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Summary text.</w:t></w:r></w:p>"#,
            // P2..=P5: Introduction (1 + 6 + 0(cap) + 0(cap) = 7 main body words)
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 1 shows the core metric.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="CapStyle"/></w:pPr><w:r><w:t>Unlabeled styled caption.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Fig. 1 | Observed trend panel.</w:t></w:r></w:p>"#,
            // P6..=P9: Methods + nested H2 (excluded by body_only)
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Solver config.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H2"/></w:pPr><w:r><w:t>Grid Setup</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Uniform grid.</w:t></w:r></w:p>"#,
            // P10..=P11: Data Availability
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Data Availability</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Public archive.</w:t></w:r></w:p>"#,
            // P12..=P13: Extended Data
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Extended Data</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Fig. 1 | Extra panel.</w:t></w:r></w:p>"#,
            // P14..=P15: References
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>References</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Doe 2024 Journal.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let full = compute_document_stats(doc, Some(styles), None, None, &StatsOptions::default())
            .unwrap();
        let filtered = compute_document_stats_filtered(
            doc,
            Some(styles),
            None,
            None,
            &StatsOptions {
                by_section: true,
                ..StatsOptions::default()
            },
            &StatsFilterOptions {
                body_only: true,
                ..StatsFilterOptions::default()
            },
        )
        .unwrap();

        // Main body only: "Introduction"(1) + "Figure 1 shows the core metric."(6) = 7
        assert_eq!(filtered.report.en_words, 7);
        assert_eq!(filtered.report.paragraphs, 2);
        assert_eq!(filtered.excluded_paragraphs, 14);
        assert_eq!(
            filtered.report.total_words_equivalent + filtered.excluded_words,
            full.total_words_equivalent
        );
        assert_eq!(
            filtered.excluded_sections_matched,
            vec![
                "Abstract",
                "Methods",
                "Data Availability",
                "Extended Data",
                "References"
            ]
        );
        assert_eq!(filtered.report.sections.len(), 1);
        assert_eq!(filtered.report.sections[0].heading, "Introduction");
        assert_eq!(filtered.active_section, None);

        // Explicitly scoping to --section Methods with --body-only preserves Methods itself.
        let methods_scoped = compute_document_stats_filtered(
            doc,
            Some(styles),
            None,
            None,
            &StatsOptions::default(),
            &StatsFilterOptions {
                body_only: true,
                section: Some("Methods".to_string()),
                ..StatsFilterOptions::default()
            },
        )
        .unwrap();
        assert_eq!(methods_scoped.active_section.as_deref(), Some("Methods"));
        // "Methods"(1) + "Solver config."(2) + "Grid Setup"(2) + "Uniform grid."(2) = 7
        assert_eq!(methods_scoped.report.en_words, 7);
    }

    #[test]
    fn filtered_stats_exclude_refs_handles_zotero_bib_fields_and_styles() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="RefEntry"><w:name w:val="Bibliography"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p>"#,
            // Body para with inline ZOTERO_ITEM citation (kept!)
            r#"<w:p><w:r><w:t xml:space="preserve">Observed pattern </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(1)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> holds.</w:t></w:r></w:p>"#,
            // Multi-paragraph ZOTERO_BIBL field (P2..=P3)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>First bib item.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Second bib item.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // Bibliography style paragraph (P4)
            r#"<w:p><w:pPr><w:pStyle w:val="RefEntry"/></w:pPr><w:r><w:t>Third styled ref.</w:t></w:r></w:p>"#,
            // References section (P5..=P6)
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>参考文献</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>中文文献条目。</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let res = compute_document_stats_filtered(
            doc,
            Some(styles),
            None,
            None,
            &StatsOptions::default(),
            &StatsFilterOptions {
                exclude_refs: true,
                ..StatsFilterOptions::default()
            },
        )
        .unwrap();

        // "Results"(1) + "Observed pattern (1) holds."(4) = 5 EN words
        assert_eq!(res.report.en_words, 5);
        assert_eq!(res.report.cjk_chars, 0);
        assert_eq!(res.report.citations, 1);
        assert_eq!(res.excluded_paragraphs, 5);
        assert_eq!(res.excluded_sections_matched, vec!["参考文献"]);
    }

    #[test]
    fn filtered_stats_exclude_captions_and_custom_sections() {
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="FigStyle"><w:name w:val="图题"/></w:style>"#,
            r#"</w:styles>"#,
        );
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Analysis</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1 summarizes key parameters.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Figure 2 | Main spatial pattern.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Table 1. Model constants.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Extended Data Table 1: Extra values.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="FigStyle"/></w:pPr><w:r><w:t>图 1 模型结构图</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>附图 2 补充实验</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>附表 1 参数表</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Appendix A: Derivations</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Proof steps here.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );

        let res = compute_document_stats_filtered(
            doc,
            Some(styles),
            None,
            None,
            &StatsOptions::default(),
            &StatsFilterOptions {
                exclude_captions: true,
                exclude_sections: vec!["appendix, nonmatching".to_string()],
                ..StatsFilterOptions::default()
            },
        )
        .unwrap();

        // Only "Analysis"(1) + "Table 1 summarizes key parameters."(5) = 6 EN words
        assert_eq!(res.report.en_words, 6);
        assert_eq!(res.report.cjk_chars, 0);
        assert_eq!(res.report.paragraphs, 2);
        assert_eq!(res.excluded_paragraphs, 8);
        assert_eq!(
            res.excluded_sections_matched,
            vec!["Appendix A: Derivations"]
        );
    }

    #[test]
    fn non_main_body_section_stems_and_traditional_heading_levels_match_cleanly() {
        assert_eq!(infer_heading_level_from_name("標題"), Some(1));
        assert_eq!(infer_heading_level_from_name("副標題"), Some(2));
        assert_eq!(infer_heading_level_from_name("標題 9"), Some(9));

        assert!(is_non_main_body_section_title(
            "Data Availability: Synthetic dataset archive"
        ));
        assert!(is_non_main_body_section_title(
            "Code Availability: Analysis scripts"
        ));
        assert!(is_non_main_body_section_title("附录（一）补充推导"));
        assert!(is_non_main_body_section_title("附錄 A"));
        assert!(is_non_main_body_section_title(
            "Supplementary Material: Extra tables"
        ));
        assert!(!is_non_main_body_section_title("Results and Discussion"));
        assert!(!is_non_main_body_section_title("Data Analysis Overview"));
    }

    #[test]
    fn inline_outline_lvl_override_handles_values_suppression_and_attr_decoding() {
        // Standard 0-based w:val converted to 1-based level (empty and start/end forms)
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>H1</w:t></w:r></w:p>"#
            ),
            Some(Some(1))
        );
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl w:val="8"></w:outlineLvl></w:pPr></w:p>"#
            ),
            Some(Some(9))
        );

        // Explicit suppression (w:val="9" or higher) returns Some(None)
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl w:val="9"/></w:pPr><w:r><w:t>Body</w:t></w:r></w:p>"#
            ),
            Some(None)
        );
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl w:val="12"/></w:pPr></w:p>"#
            ),
            Some(None)
        );
        assert_eq!(
            extract_inline_outline_lvl(r#"<w:p><w:pPr><w:outlineLvl w:val="9"/></w:pPr></w:p>"#),
            None
        );

        // Unprefixed val attribute
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl val="2"/></w:pPr></w:p>"#
            ),
            Some(Some(3))
        );

        // XML-escaped attribute values (decimal & hex character references)
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl w:val="&#48;"/></w:pPr></w:p>"#
            ),
            Some(Some(1))
        );
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl val="&#x33;"/></w:pPr></w:p>"#
            ),
            Some(Some(4))
        );
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:outlineLvl w:val=" &#57; "/></w:pPr></w:p>"#
            ),
            Some(None)
        );
    }

    #[test]
    fn inline_outline_lvl_override_ignores_guarded_revision_and_fallback_containers() {
        // w:del
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:del><w:outlineLvl w:val="0"/></w:del></w:pPr></w:p>"#
            ),
            None
        );
        // w:moveFrom
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:moveFrom><w:outlineLvl w:val="1"/></w:moveFrom></w:pPr></w:p>"#
            ),
            None
        );
        // w:sectPrChange
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:sectPr><w:sectPrChange><w:outlineLvl w:val="0"/></w:sectPrChange></w:sectPr></w:pPr></w:p>"#
            ),
            None
        );
        // w:pPrChange
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:pPrChange><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr></w:p>"#
            ),
            None
        );
        // mc:Fallback
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><mc:AlternateContent><mc:Fallback><w:outlineLvl w:val="0"/></mc:Fallback></mc:AlternateContent></w:pPr></w:p>"#
            ),
            None
        );
        // w:txbxContent
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:r><mc:AlternateContent><mc:Choice><w:drawing><w:txbxContent><w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:p></w:txbxContent></w:drawing></mc:Choice></mc:AlternateContent></w:r></w:p>"#
            ),
            None
        );

        // Guarded container followed by a live outlineLvl still resolves the live override
        assert_eq!(
            extract_inline_outline_lvl_override(
                r#"<w:p><w:pPr><w:pPrChange><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange><w:del><w:outlineLvl w:val="1"/></w:del><w:outlineLvl w:val="2"/></w:pPr></w:p>"#
            ),
            Some(Some(3))
        );
    }
}
