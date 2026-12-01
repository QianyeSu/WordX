use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, escape_xml_attr, escape_xml_text, extract_editable_clusters,
    space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};

const HYPERLINK_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";

/// A single `<w:hyperlink>` parsed from `word/document.xml` and enriched with
/// target metadata from `word/_rels/document.xml.rels`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HyperlinkItem {
    pub index: usize,
    #[serde(default)]
    pub r_id: Option<String>,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub target_mode: Option<String>,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
    pub broken: bool,
}

/// A `<w:hyperlink r:id="...">` whose relationship is missing or invalid in `document.xml.rels`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokenHyperlink {
    pub index: usize,
    pub r_id: String,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
    pub reason: String,
}

/// Output returned after inserting an external hyperlink.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddHyperlinkResult {
    pub r_id: String,
    pub url: String,
    pub para_idx: usize,
    pub target_text: String,
    pub updated_doc_xml: String,
    pub updated_rels_xml: String,
}

#[derive(Debug, Clone)]
struct RelEntry {
    target: String,
    target_mode: Option<String>,
}

/// Lists all `<w:hyperlink>` elements in `word/document.xml`, resolving external targets
/// from `word/_rels/document.xml.rels`.
pub fn list_hyperlinks(doc_xml: &str, rels_xml: &str) -> Result<Vec<HyperlinkItem>, ReviewError> {
    let rels = parse_rels_map(rels_xml)?;
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut items = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut fallback_depth = 0usize;
    let mut in_t = false;

    struct ActiveLink {
        index: usize,
        r_id: Option<String>,
        anchor: Option<String>,
        para_idx: Option<usize>,
        text: String,
    }
    let mut active: Option<ActiveLink> = None;

    let finalize = |link: ActiveLink, items: &mut Vec<HyperlinkItem>| {
        let (url, target_mode, broken) = if let Some(ref rid) = link.r_id {
            if rid.trim().is_empty() {
                (None, None, true)
            } else if let Some(entry) = rels.get(rid) {
                let empty_target = entry.target.trim().is_empty();
                (
                    Some(entry.target.clone()),
                    entry.target_mode.clone(),
                    empty_target,
                )
            } else {
                (None, None, true)
            }
        } else {
            let missing_anchor = link.anchor.as_deref().is_none_or(|a| a.trim().is_empty());
            (None, None, missing_anchor)
        };

        items.push(HyperlinkItem {
            index: link.index,
            r_id: link.r_id,
            anchor: link.anchor,
            url,
            target_mode,
            text: link.text,
            para_idx: link.para_idx,
            broken,
        });
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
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
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:hyperlink" => {
                        let (r_id, anchor) = extract_hyperlink_attrs(e);
                        active = Some(ActiveLink {
                            index: items.len(),
                            r_id,
                            anchor,
                            para_idx: para_stack.last().copied(),
                            text: String::new(),
                        });
                    }
                    "w:t" if active.is_some() => {
                        in_t = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:hyperlink" => {
                        let (r_id, anchor) = extract_hyperlink_attrs(e);
                        finalize(
                            ActiveLink {
                                index: items.len(),
                                r_id,
                                anchor,
                                para_idx: para_stack.last().copied(),
                                text: String::new(),
                            },
                            &mut items,
                        );
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_t => {
                if let Some(ref mut link) = active {
                    link.text.push_str(&e.xml10_content());
                }
            }
            Ok(Event::GeneralRef(ref e)) if in_t => {
                if let Some(ref mut link) = active {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        link.text.push_str(&t);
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
                match qn.as_ref() {
                    "w:p" => {
                        para_stack.pop();
                    }
                    "w:t" => in_t = false,
                    "w:hyperlink" => {
                        if let Some(link) = active.take() {
                            finalize(link, &mut items);
                        }
                    }
                    _ => {}
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(items)
}

/// Inserts an external `<Relationship TargetMode="External">` into `rels_xml` and wraps
/// `target_text` in `<w:hyperlink r:id="...">` with `Hyperlink` character style via `PatchSet`.
pub fn add_hyperlink(
    doc_xml: &str,
    rels_xml: &str,
    selector: &ParaSelector,
    target_text: &str,
    url: &str,
) -> Result<AddHyperlinkResult, ReviewError> {
    if target_text.is_empty() {
        return Err(ReviewError::Edit("target_text cannot be empty".into()));
    }
    if url.trim().is_empty() {
        return Err(ReviewError::Edit("hyperlink URL cannot be empty".into()));
    }

    let index = DocumentIndex::parse(doc_xml)?;
    let para = resolve_paragraph(&index, selector)?;
    let existing_links = collect_hyperlink_spans(doc_xml, para.span)?;

    let clusters = extract_editable_clusters(doc_xml, para.span)?;
    let mut matched = None;
    let mut saw_nested_match = false;
    for c in &clusters {
        let mut search_from = 0usize;
        while let Some(rel_pos) = c.combined_text[search_from..].find(target_text) {
            let m_start = search_from + rel_pos;
            let m_end = m_start + target_text.len();

            let mut acc = 0usize;
            let mut run_offsets = Vec::with_capacity(c.runs.len());
            for r in &c.runs {
                let next = acc + r.text.len();
                run_offsets.push((acc, next));
                acc = next;
            }
            let first_idx = run_offsets.iter().position(|(_, e)| *e > m_start).unwrap();
            let last_idx = run_offsets.iter().rposition(|(s, _)| *s < m_end).unwrap();
            let span_start = c.runs[first_idx].run_span.start;
            let span_end = c.runs[last_idx].run_span.end;

            let inside_existing = existing_links
                .iter()
                .any(|sp| span_start >= sp.start && span_end <= sp.end);
            if inside_existing {
                saw_nested_match = true;
                search_from = m_start + 1;
                continue;
            }

            matched = Some((c, run_offsets, first_idx, last_idx, m_start, m_end));
            break;
        }
        if matched.is_some() {
            break;
        }
    }

    let (cluster, run_offsets, first_idx, last_idx, m_start, m_end) = matched.ok_or_else(|| {
        if saw_nested_match {
            ReviewError::Edit(format!(
                "target '{target_text}' in p{} is already inside a <w:hyperlink>",
                para.index
            ))
        } else {
            ReviewError::Edit(format!(
                "hyperlink target '{target_text}' not found in p{}",
                para.index
            ))
        }
    })?;

    let (updated_rels_xml, r_id) = append_external_hyperlink_rel(rels_xml, url)?;

    let span = ByteSpan {
        start: cluster.runs[first_idx].run_span.start,
        end: cluster.runs[last_idx].run_span.end,
    };
    let rpr_start = cluster.runs[first_idx].rpr_xml.as_deref().unwrap_or("");
    let rpr_end = cluster.runs[last_idx].rpr_xml.as_deref().unwrap_or("");
    let hyperlink_rpr = inject_hyperlink_style(cluster.runs[first_idx].rpr_xml.as_deref());

    let lead = &cluster.combined_text[run_offsets[first_idx].0..m_start];
    let mid = &cluster.combined_text[m_start..m_end];
    let tail = &cluster.combined_text[m_end..run_offsets[last_idx].1];

    let mut rebuilt = String::new();
    if !lead.is_empty() {
        rebuilt.push_str(&format!(
            "<w:r>{rpr_start}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(lead),
            escape_xml_text(lead)
        ));
    }
    rebuilt.push_str(&format!(
        r#"<w:hyperlink r:id="{}"><w:r>{hyperlink_rpr}<w:t{}>{}</w:t></w:r></w:hyperlink>"#,
        escape_xml_attr(&r_id),
        space_preserve_attr(mid),
        escape_xml_text(mid)
    ));
    if !tail.is_empty() {
        rebuilt.push_str(&format!(
            "<w:r>{rpr_end}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(tail),
            escape_xml_text(tail)
        ));
    }

    let mut doc_patches = PatchSet::new();
    doc_patches.replace(span, rebuilt);
    let updated_doc_xml = doc_patches.apply(doc_xml)?;

    Ok(AddHyperlinkResult {
        r_id,
        url: url.to_string(),
        para_idx: para.index,
        target_text: mid.to_string(),
        updated_doc_xml,
        updated_rels_xml,
    })
}

/// Validates every `<w:hyperlink r:id="...">` in `word/document.xml` against
/// `word/_rels/document.xml.rels`, returning all dangling or empty-target hyperlinks.
pub fn validate_hyperlinks(doc_xml: &str, rels_xml: &str) -> Vec<BrokenHyperlink> {
    let Ok(rels) = parse_rels_map(rels_xml) else {
        return Vec::new();
    };
    let Ok(items) = list_hyperlinks(doc_xml, rels_xml) else {
        return Vec::new();
    };

    let mut broken = Vec::new();
    for item in items {
        let Some(rid) = item.r_id else {
            continue;
        };
        if rid.trim().is_empty() {
            broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid,
                text: item.text,
                para_idx: item.para_idx,
                reason: "empty r:id attribute on <w:hyperlink>".to_string(),
            });
            continue;
        }
        match rels.get(&rid) {
            None => broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text,
                para_idx: item.para_idx,
                reason: format!("relationship '{rid}' missing from word/_rels/document.xml.rels"),
            }),
            Some(entry) if entry.target.trim().is_empty() => broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text,
                para_idx: item.para_idx,
                reason: format!("relationship '{rid}' has an empty Target"),
            }),
            _ => {}
        }
    }
    broken
}

fn parse_rels_map(rels_xml: &str) -> Result<HashMap<String, RelEntry>, ReviewError> {
    let mut map = HashMap::new();
    if rels_xml.trim().is_empty() {
        return Ok(map);
    }

    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    let mut id = None;
                    let mut target = None;
                    let mut target_mode = None;
                    for attr in e.attributes().flatten() {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        match attr.key.as_ref() {
                            "Id" => id = Some(val),
                            "Target" => target = Some(val),
                            "TargetMode" => target_mode = Some(val),
                            _ => {}
                        }
                    }
                    if let (Some(rid), Some(tgt)) = (id, target) {
                        map.insert(
                            rid,
                            RelEntry {
                                target: tgt,
                                target_mode,
                            },
                        );
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(map)
}

fn append_external_hyperlink_rel(
    rels_xml: &str,
    url: &str,
) -> Result<(String, String), ReviewError> {
    if rels_xml.trim().is_empty() {
        let r_id = "rId1".to_string();
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="{r_id}" Type="{HYPERLINK_REL_TYPE}" Target="{}" TargetMode="External"/></Relationships>"#,
            escape_xml_attr(url)
        );
        verify_well_formed_xml(&created)?;
        return Ok((created, r_id));
    }

    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Id" {
                            let val = attr.value.as_ref();
                            if let Some(num) = val.strip_prefix("rId").and_then(|s| s.parse().ok())
                            {
                                max_id = max_id.max(num);
                            }
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let r_id = format!("rId{}", max_id + 1);
    let tag = format!(
        r#"<Relationship Id="{r_id}" Type="{HYPERLINK_REL_TYPE}" Target="{}" TargetMode="External"/>"#,
        escape_xml_attr(url)
    );

    let mut patches = PatchSet::new();
    if let Some(close) = rels_xml.rfind("</Relationships>") {
        patches.insert_at(close, tag);
        return Ok((patches.apply(rels_xml)?, r_id));
    }
    if let Some(open_pos) = rels_xml.find("<Relationships") {
        if let Some(rel_end) = rels_xml[open_pos..].find("/>") {
            let slash_pos = open_pos + rel_end;
            patches.replace(
                ByteSpan {
                    start: slash_pos,
                    end: slash_pos + 2,
                },
                format!(">{tag}</Relationships>"),
            );
            return Ok((patches.apply(rels_xml)?, r_id));
        }
    }
    Err(ReviewError::Xml(
        "missing </Relationships> in word/_rels/document.xml.rels".into(),
    ))
}

fn extract_hyperlink_attrs(
    e: &quick_xml::events::BytesStart<'_>,
) -> (Option<String>, Option<String>) {
    let mut r_id = None;
    let mut anchor = None;
    for attr in e.attributes().flatten() {
        let val = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| attr.value.to_string());
        match attr.key.as_ref() {
            "r:id" => r_id = Some(val),
            "w:anchor" => anchor = Some(val),
            _ => {}
        }
    }
    (r_id, anchor)
}

fn collect_hyperlink_spans(
    doc_xml: &str,
    para_span: ByteSpan,
) -> Result<Vec<ByteSpan>, ReviewError> {
    let base = para_span.start;
    let p_xml = para_span.slice(doc_xml);
    let mut reader = Reader::from_str(p_xml);
    reader.config_mut().trim_text(false);

    let mut spans = Vec::new();
    let mut start_stack: Vec<usize> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == "w:hyperlink" => {
                start_stack.push(base + ev_start);
            }
            Event::Empty(ref e) if e.name().as_ref() == "w:hyperlink" => {
                spans.push(ByteSpan {
                    start: base + ev_start,
                    end: base + ev_end,
                });
            }
            Event::End(ref e) if e.name().as_ref() == "w:hyperlink" => {
                if let Some(start) = start_stack.pop() {
                    spans.push(ByteSpan {
                        start,
                        end: base + ev_end,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(spans)
}

fn inject_hyperlink_style(rpr_xml: Option<&str>) -> String {
    let Some(rpr) = rpr_xml.map(str::trim).filter(|s| !s.is_empty()) else {
        return r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string();
    };
    if rpr == "<w:rPr/>" || !rpr.starts_with("<w:rPr") {
        return r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string();
    }

    // If <w:rStyle .../> already exists inside <w:rPr>, replace its span cleanly.
    let mut reader = Reader::from_str(rpr);
    reader.config_mut().trim_text(false);
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if e.name().as_ref() == "w:rStyle" => {
                let mut ps = PatchSet::new();
                ps.replace(
                    ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    },
                    r#"<w:rStyle w:val="Hyperlink"/>"#,
                );
                if let Ok(patched) = ps.apply(rpr) {
                    return patched;
                }
                break;
            }
            Event::Start(ref e) if e.name().as_ref() == "w:rStyle" => {
                // Consume until matching </w:rStyle>
                let mut end_pos = ev_end;
                while let Ok(inner) = reader.read_event() {
                    end_pos = reader.buffer_position() as usize;
                    match inner {
                        Event::Eof => break,
                        Event::End(ref end_e) if end_e.name().as_ref() == "w:rStyle" => break,
                        _ => {}
                    }
                }
                let mut ps = PatchSet::new();
                ps.replace(
                    ByteSpan {
                        start: ev_start,
                        end: end_pos,
                    },
                    r#"<w:rStyle w:val="Hyperlink"/>"#,
                );
                if let Ok(patched) = ps.apply(rpr) {
                    return patched;
                }
                break;
            }
            _ => {}
        }
    }

    if let Some(gt) = rpr.find('>') {
        let mut out = String::with_capacity(rpr.len() + 32);
        out.push_str(&rpr[..=gt]);
        out.push_str(r#"<w:rStyle w:val="Hyperlink"/>"#);
        out.push_str(&rpr[gt + 1..]);
        out
    } else {
        r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_lists_and_validates_hyperlinks() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:t>Download dataset from ESGF portal today.</w:t></w:r></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

        let res = add_hyperlink(
            doc,
            rels,
            &ParaSelector::Index(0),
            "ESGF portal",
            "https://esgf-node.llnl.gov/",
        )
        .unwrap();

        assert_eq!(res.r_id, "rId2");
        assert_eq!(res.para_idx, 0);
        assert_eq!(res.target_text, "ESGF portal");
        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_rels_xml).unwrap();
        assert!(res.updated_rels_xml.contains(r#"Id="rId2""#));
        assert!(
            res.updated_rels_xml
                .contains(r#"Target="https://esgf-node.llnl.gov/" TargetMode="External""#)
        );
        assert!(
            res.updated_doc_xml
                .contains(r#"<w:hyperlink r:id="rId2"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/>"#)
        );

        let idx = DocumentIndex::parse(&res.updated_doc_xml).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            "Download dataset from ESGF portal today."
        );

        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].r_id.as_deref(), Some("rId2"));
        assert_eq!(items[0].url.as_deref(), Some("https://esgf-node.llnl.gov/"));
        assert_eq!(items[0].target_mode.as_deref(), Some("External"));
        assert_eq!(items[0].text, "ESGF portal");
        assert!(!items[0].broken);

        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());

        // Broken hyperlink check: missing rId99
        let broken_doc = res
            .updated_doc_xml
            .replace(r#"r:id="rId2""#, r#"r:id="rId99""#);
        let broken = validate_hyperlinks(&broken_doc, &res.updated_rels_xml);
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].r_id, "rId99");
        assert_eq!(broken[0].text, "ESGF portal");
        assert!(broken[0].reason.contains("missing"));
    }

    #[test]
    fn rejects_wrapping_text_already_inside_hyperlink() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId1"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>existing link</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/></Relationships>"#;

        let err = add_hyperlink(
            doc,
            rels,
            &ParaSelector::Index(0),
            "existing link",
            "https://other.org",
        )
        .unwrap_err();
        assert!(err.to_string().contains("already inside"));
    }
}
