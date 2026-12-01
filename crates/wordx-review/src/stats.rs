use std::collections::{BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_cite::detect_citations;
use wordx_span::{ByteSpan, DocumentIndex, PatchSet};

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
    if lower == "title" || trimmed == "标题" {
        return Some(1);
    }
    if lower == "subtitle" || trimmed == "副标题" {
        return Some(2);
    }
    if let Some(rest) = lower.strip_prefix("heading")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    if let Some(rest) = trimmed.strip_prefix("标题")
        && let Ok(lvl) = rest.trim().parse::<u8>()
        && (1..=9).contains(&lvl)
    {
        return Some(lvl);
    }
    None
}

/// Parses `word/styles.xml` into a map of paragraph `w:styleId -> 1-based heading level`.
pub fn parse_styles_heading_levels(styles_xml: &str) -> HashMap<String, u8> {
    let mut map = HashMap::new();
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut cur_id: Option<String> = None;
    let mut cur_level: Option<u8> = None;
    let mut cur_name: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:style" => {
                    let mut is_para = true;
                    let mut style_id = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            b"w:type" => is_para = a.value.as_ref() == b"paragraph",
                            b"w:styleId" => {
                                style_id = Some(String::from_utf8_lossy(&a.value).into_owned());
                            }
                            _ => {}
                        }
                    }
                    if is_para {
                        cur_id = style_id;
                        cur_level = None;
                        cur_name = None;
                    } else {
                        cur_id = None;
                    }
                }
                b"w:name" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val" {
                            cur_name = Some(String::from_utf8_lossy(&a.value).into_owned());
                        }
                    }
                }
                b"w:outlineLvl" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val"
                            && let Ok(v) = String::from_utf8_lossy(&a.value).trim().parse::<u8>()
                            && v <= 8
                        {
                            cur_level = Some(v + 1);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                b"w:name" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val" {
                            cur_name = Some(String::from_utf8_lossy(&a.value).into_owned());
                        }
                    }
                }
                b"w:outlineLvl" if cur_id.is_some() => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val"
                            && let Ok(v) = String::from_utf8_lossy(&a.value).trim().parse::<u8>()
                            && v <= 8
                        {
                            cur_level = Some(v + 1);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:style" => {
                if let Some(id) = cur_id.take() {
                    let resolved = cur_level
                        .or_else(|| cur_name.as_deref().and_then(infer_heading_level_from_name))
                        .or_else(|| infer_heading_level_from_name(&id));
                    if let Some(lvl) = resolved {
                        map.insert(id, lvl);
                    }
                }
                cur_level = None;
                cur_name = None;
            }
            _ => {}
        }
    }

    map
}

/// Extracts an inline `<w:outlineLvl w:val="..."/>` (converted to 1-based level) from `<w:pPr>`.
pub fn extract_inline_outline_lvl(para_xml: &str) -> Option<u8> {
    if !para_xml.contains("outlineLvl") {
        return None;
    }
    let mut reader = Reader::from_str(para_xml);
    let mut in_ppr = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:pPr" => in_ppr = true,
                b"w:outlineLvl" if in_ppr => {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref() == b"w:val"
                            && let Ok(v) = String::from_utf8_lossy(&a.value).trim().parse::<u8>()
                            && v <= 8
                        {
                            return Some(v + 1);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_ppr && e.name().as_ref() == b"w:outlineLvl" => {
                for a in e.attributes().flatten() {
                    if a.key.as_ref() == b"w:val"
                        && let Ok(v) = String::from_utf8_lossy(&a.value).trim().parse::<u8>()
                        && v <= 8
                    {
                        return Some(v + 1);
                    }
                }
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:pPr" => break,
            _ => {}
        }
    }
    None
}

fn compute_slice_section_stats(
    heading: String,
    level: u8,
    start_p_idx: usize,
    end_p_idx: usize,
    idx: &DocumentIndex,
    opts: &StatsOptions,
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
        if let Some(ti) = p.table_idx {
            seen_tables.insert(ti);
        }
        if p.has_drawings {
            figures += 1;
        }
        if opts.exclude_tables && p.in_table {
            continue;
        }
        paragraphs += 1;
        let text = match opts.view {
            StatsView::Final => &p.final_text,
            StatsView::Original => &p.original_text,
        };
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

/// Computes EN/CJK word counts, character counts, reading time, structural counts, and
/// optional per-section breakdowns in a single pass over `DocumentIndex`.
pub fn compute_document_stats(
    doc_xml: &str,
    styles_xml: Option<&str>,
    footnotes_xml: Option<&str>,
    endnotes_xml: Option<&str>,
    opts: &StatsOptions,
) -> Result<DocStatsReport, ReviewError> {
    let idx = DocumentIndex::parse(doc_xml)?;
    let mut m = TextMetrics::default();
    let mut paragraphs = 0usize;
    let mut non_empty_paragraphs = 0usize;

    for p in &idx.paragraphs {
        if opts.exclude_tables && p.in_table {
            continue;
        }
        paragraphs += 1;
        let text = match opts.view {
            StatsView::Final => &p.final_text,
            StatsView::Original => &p.original_text,
        };
        if !text.trim().is_empty() {
            non_empty_paragraphs += 1;
        }
        m.add_assign(count_text_metrics(text));
    }

    let fn_items = match footnotes_xml {
        Some(xml) => list_notes(xml, doc_xml, NoteKind::Footnote)?,
        None => Vec::new(),
    };
    let en_items = match endnotes_xml {
        Some(xml) => list_notes(xml, doc_xml, NoteKind::Endnote)?,
        None => Vec::new(),
    };

    if opts.include_footnotes {
        for item in fn_items.iter().chain(en_items.iter()) {
            m.add_assign(count_text_metrics(&item.text));
        }
    }

    let sections = if opts.by_section && !idx.paragraphs.is_empty() {
        let style_levels = styles_xml
            .map(parse_styles_heading_levels)
            .unwrap_or_default();
        let mut raw_headings: Vec<(usize, u8, String)> = Vec::new();
        for p in &idx.paragraphs {
            let lvl = extract_inline_outline_lvl(p.span.slice(doc_xml)).or_else(|| {
                p.style.as_deref().and_then(|st| {
                    style_levels
                        .get(st)
                        .copied()
                        .or_else(|| infer_heading_level_from_name(st))
                })
            });
            let Some(level) = lvl else {
                continue;
            };
            let title = p.final_text.trim().to_string();
            if title.is_empty() {
                continue;
            }
            raw_headings.push((p.index, level, title));
        }

        let last_p_idx = idx.paragraphs.len() - 1;
        let mut out = Vec::new();
        if raw_headings.is_empty() {
            out.push(compute_slice_section_stats(
                "(Document)".to_string(),
                0,
                0,
                last_p_idx,
                &idx,
                opts,
            ));
        } else {
            let first_h = raw_headings[0].0;
            if first_h > 0 {
                let pre = compute_slice_section_stats(
                    "(Preamble)".to_string(),
                    0,
                    0,
                    first_h - 1,
                    &idx,
                    opts,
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
                out.push(compute_slice_section_stats(
                    title.clone(),
                    *level,
                    *start,
                    end,
                    &idx,
                    opts,
                ));
            }
        }
        out
    } else {
        Vec::new()
    };

    let total_words_equivalent = m.en_words + m.cjk_chars;
    let raw_minutes = m.en_words as f64 / 200.0 + m.cjk_chars as f64 / 300.0;
    let reading_time_minutes = (raw_minutes * 100.0).round() / 100.0;

    Ok(DocStatsReport {
        en_words: m.en_words,
        cjk_chars: m.cjk_chars,
        total_words_equivalent,
        chars_no_spaces: m.chars_no_spaces,
        chars_with_spaces: m.chars_with_spaces,
        paragraphs,
        non_empty_paragraphs,
        tables: idx.tables.len(),
        figures: idx.drawing_count,
        equations: idx.math_spans.len(),
        citations: detect_citations(doc_xml, &idx).len(),
        footnotes: fn_items.len(),
        endnotes: en_items.len(),
        reading_time_minutes,
        sections,
    })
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
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "Properties" {
                    let qname = String::from_utf8_lossy(e.name().as_ref()).into_owned();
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
                    let qname = String::from_utf8_lossy(e.name().as_ref()).into_owned();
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
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if let Some(idx) = targets.iter().position(|(t, _)| *t == local) {
                    active = Some((idx, ev_end));
                }
            }
            Event::End(ref e) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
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
}
