use quick_xml::Reader;
use quick_xml::events::Event;
use wordx_span::{ByteSpan, PatchSet, escape_xml_attr, escape_xml_text, verify_well_formed_xml};

use crate::CiteError;

const CUSTOM_PROPS_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties";
const CUSTOM_PROPS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.custom-properties+xml";
const CUSTOM_PROPS_FMTID: &str = "{D5CDD505-2E9C-101B-9397-08002B2CF9AE}";

/// Splits a Zotero preference XML string into 255-character UTF-8/char chunks
/// matching Zotero's `ZOTERO_PREF_1`, `ZOTERO_PREF_2`, ... Word custom property format.
pub fn chunk_zotero_pref(pref_xml: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = pref_xml.chars().collect();
    if chars.is_empty() {
        return vec![("ZOTERO_PREF_1".to_string(), String::new())];
    }
    chars
        .chunks(255)
        .enumerate()
        .map(|(i, chunk)| {
            (
                format!("ZOTERO_PREF_{}", i + 1),
                chunk.iter().collect::<String>(),
            )
        })
        .collect()
}

/// Builds a default Zotero preference XML payload using the given CSL style URI
/// (or Nature style by default).
pub fn default_zotero_pref_xml(style_id: Option<&str>, session_id: &str) -> String {
    let style = style_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_style_uri)
        .unwrap_or_else(|| "http://www.zotero.org/styles/nature".to_string());
    format!(
        r#"<data data-version="3" zotero-version="7.0.0"><session id="{}"/><style id="{}" hasBibliography="0" bibliographyStyleHasBeenSet="1"/><prefs><pref name="fieldType" value="Field"/></prefs></data>"#,
        escape_xml_attr(session_id),
        escape_xml_attr(&style)
    )
}

fn normalize_style_uri(style: &str) -> String {
    if style.starts_with("http://") || style.starts_with("https://") {
        style.to_string()
    } else {
        format!("http://www.zotero.org/styles/{style}")
    }
}

/// Ensures `docProps/custom.xml` contains `ZOTERO_PREF_*` entries.
/// If `ZOTERO_PREF_1` already exists, returns `(existing_xml, false)` untouched!
pub fn ensure_zotero_prefs(
    existing_custom_xml: Option<&str>,
    style_id: Option<&str>,
    session_id: &str,
) -> Result<(String, bool), CiteError> {
    if let Some(existing) = existing_custom_xml {
        if has_zotero_pref(existing) {
            return Ok((existing.to_string(), false));
        }
        let max_pid = max_property_pid(existing);
        let pref_xml = default_zotero_pref_xml(style_id, session_id);
        let chunks = chunk_zotero_pref(&pref_xml);
        let props_xml = render_property_elements(&chunks, max_pid + 1);
        if let Some(close_idx) = existing.rfind("</Properties>") {
            let mut updated = String::with_capacity(existing.len() + props_xml.len());
            updated.push_str(&existing[..close_idx]);
            updated.push_str(&props_xml);
            updated.push_str(&existing[close_idx..]);
            verify_well_formed_xml(&updated)?;
            return Ok((updated, true));
        }
    }

    let pref_xml = default_zotero_pref_xml(style_id, session_id);
    let chunks = chunk_zotero_pref(&pref_xml);
    let props_xml = render_property_elements(&chunks, 2);
    let created = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">{}</Properties>"#,
        props_xml
    );
    verify_well_formed_xml(&created)?;
    Ok((created, true))
}

/// Ensures `ZOTERO_PREF_*` in `docProps/custom.xml` marks `hasBibliography="1"`
/// so Zotero recognizes a pre-inserted `ADDIN ZOTERO_BIBL` field without needing
/// manual Add/Edit Bibliography initialization.
pub fn mark_zotero_has_bibliography(
    existing_custom_xml: Option<&str>,
    style_id: Option<&str>,
    session_id: &str,
) -> Result<(String, bool), CiteError> {
    let base_xml = match existing_custom_xml {
        Some(existing) if has_zotero_pref(existing) => existing.to_string(),
        Some(existing) => ensure_zotero_prefs(Some(existing), style_id, session_id)?.0,
        None => ensure_zotero_prefs(None, style_id, session_id)?.0,
    };

    let (pref_entries, max_other_pid) = extract_zotero_pref_properties(&base_xml)?;
    if pref_entries.is_empty() {
        return Ok((base_xml, existing_custom_xml.is_none()));
    }

    let full_pref: String = pref_entries.iter().map(|(_, _, val)| val.as_str()).collect();
    let (updated_pref, pref_changed) = set_has_bibliography_flag(&full_pref);
    if !pref_changed {
        let created_new = existing_custom_xml.is_none();
        return Ok((base_xml, created_new));
    }

    let chunks = chunk_zotero_pref(&updated_pref);
    let new_props = render_property_elements(&chunks, max_other_pid + 1);
    let close_idx = base_xml.rfind("</Properties>").ok_or_else(|| {
        wordx_span::SpanError::XmlParse {
            offset: base_xml.len(),
            detail: "missing </Properties> in docProps/custom.xml".into(),
        }
    })?;

    let mut patches = PatchSet::new();
    for (_, span, _) in &pref_entries {
        patches.delete(*span);
    }
    patches.insert_at(close_idx, new_props);
    let updated = patches.apply(&base_xml)?;
    Ok((updated, true))
}

fn extract_zotero_pref_properties(
    xml: &str,
) -> Result<(Vec<(usize, ByteSpan, String)>, i64), CiteError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut entries = Vec::new();
    let mut max_other_pid = 1i64;
    let mut active_prop: Option<(Option<usize>, i64, usize, String)> = None;
    let mut in_lpwstr = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| {
            wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            }
        })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == b"property" => {
                let mut pid = 0i64;
                let mut pref_num = None;
                for attr in e.attributes().flatten() {
                    let val = String::from_utf8_lossy(&attr.value);
                    match attr.key.as_ref() {
                        b"pid" => {
                            if let Ok(p) = val.parse::<i64>() {
                                pid = p;
                            }
                        }
                        b"name" => {
                            if let Some(num) = val
                                .strip_prefix("ZOTERO_PREF_")
                                .and_then(|s| s.parse::<usize>().ok())
                            {
                                pref_num = Some(num);
                            }
                        }
                        _ => {}
                    }
                }
                if pref_num.is_none() {
                    max_other_pid = max_other_pid.max(pid);
                }
                active_prop = Some((pref_num, pid, ev_start, String::new()));
            }
            Event::Empty(ref e) if e.local_name().as_ref() == b"property" => {
                let mut pid = 0i64;
                let mut is_pref = false;
                for attr in e.attributes().flatten() {
                    let val = String::from_utf8_lossy(&attr.value);
                    if attr.key.as_ref() == b"pid" {
                        if let Ok(p) = val.parse::<i64>() {
                            pid = p;
                        }
                    } else if attr.key.as_ref() == b"name" && val.starts_with("ZOTERO_PREF_") {
                        is_pref = true;
                    }
                }
                if !is_pref {
                    max_other_pid = max_other_pid.max(pid);
                }
            }
            Event::Start(ref e) if active_prop.is_some() && e.local_name().as_ref() == b"lpwstr" => {
                in_lpwstr = true;
            }
            Event::Text(ref e) if in_lpwstr => {
                if let Some((_, _, _, ref mut buf)) = active_prop {
                    if let Ok(t) = e.unescape() {
                        buf.push_str(&t);
                    }
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == b"lpwstr" => {
                in_lpwstr = false;
            }
            Event::End(ref e) if e.local_name().as_ref() == b"property" => {
                if let Some((Some(num), _pid, start, buf)) = active_prop.take() {
                    entries.push((num, ByteSpan { start, end: ev_end }, buf));
                }
            }
            _ => {}
        }
    }

    entries.sort_by_key(|(num, _, _)| *num);
    Ok((entries, max_other_pid))
}

fn set_has_bibliography_flag(pref_xml: &str) -> (String, bool) {
    if pref_xml.contains(r#"hasBibliography="1""#) {
        return (pref_xml.to_string(), false);
    }
    if pref_xml.contains(r#"hasBibliography="0""#) {
        return (
            pref_xml.replacen(r#"hasBibliography="0""#, r#"hasBibliography="1""#, 1),
            true,
        );
    }
    if let Some(pos) = pref_xml.find("<style ") {
        let rest = &pref_xml[pos..];
        if let Some(rel_end) = rest.find("/>").or_else(|| rest.find('>')) {
            let ins = pos + rel_end;
            let mut out = String::with_capacity(pref_xml.len() + 24);
            out.push_str(&pref_xml[..ins]);
            out.push_str(r#" hasBibliography="1""#);
            out.push_str(&pref_xml[ins..]);
            return (out, true);
        }
    }
    (pref_xml.to_string(), false)
}

fn has_zotero_pref(xml: &str) -> bool {
    xml.contains(r#"name="ZOTERO_PREF_1""#) || xml.contains(r#"name="ZOTERO_PREF_""#)
}

fn max_property_pid(xml: &str) -> i64 {
    let mut reader = Reader::from_str(xml);
    let mut max_pid = 1i64;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"property" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"pid" {
                            if let Ok(v) = String::from_utf8_lossy(&attr.value).parse::<i64>() {
                                max_pid = max_pid.max(v);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    max_pid
}

fn render_property_elements(chunks: &[(String, String)], start_pid: i64) -> String {
    let mut out = String::new();
    for (idx, (name, val)) in chunks.iter().enumerate() {
        let pid = start_pid + idx as i64;
        out.push_str(&format!(
            r#"<property fmtid="{CUSTOM_PROPS_FMTID}" pid="{pid}" name="{}"><vt:lpwstr>{}</vt:lpwstr></property>"#,
            escape_xml_attr(name),
            escape_xml_text(val)
        ));
    }
    out
}

/// Ensures `_rels/.rels` declares `docProps/custom.xml` when `custom.xml` is newly added.
pub fn ensure_custom_props_in_root_rels(rels_xml: &str) -> Result<(String, bool), CiteError> {
    if rels_xml.contains("docProps/custom.xml") || rels_xml.contains(CUSTOM_PROPS_REL_TYPE) {
        return Ok((rels_xml.to_string(), false));
    }
    let next_num = max_rid_num(rels_xml) + 1;
    let rel_tag = format!(
        r#"<Relationship Id="rId{next_num}" Type="{CUSTOM_PROPS_REL_TYPE}" Target="docProps/custom.xml"/>"#
    );
    let close_idx = rels_xml.rfind("</Relationships>").ok_or_else(|| {
        wordx_span::SpanError::XmlParse {
            offset: rels_xml.len(),
            detail: "missing </Relationships>".into(),
        }
    })?;
    let mut updated = String::with_capacity(rels_xml.len() + rel_tag.len());
    updated.push_str(&rels_xml[..close_idx]);
    updated.push_str(&rel_tag);
    updated.push_str(&rels_xml[close_idx..]);
    verify_well_formed_xml(&updated)?;
    Ok((updated, true))
}

/// Ensures `[Content_Types].xml` declares `<Override PartName="/docProps/custom.xml" .../>`.
pub fn ensure_custom_props_in_content_types(
    ct_xml: &str,
) -> Result<(String, bool), CiteError> {
    if ct_xml.contains("/docProps/custom.xml") {
        return Ok((ct_xml.to_string(), false));
    }
    let override_tag = format!(
        r#"<Override PartName="/docProps/custom.xml" ContentType="{CUSTOM_PROPS_CONTENT_TYPE}"/>"#
    );
    let close_idx = ct_xml.rfind("</Types>").ok_or_else(|| {
        wordx_span::SpanError::XmlParse {
            offset: ct_xml.len(),
            detail: "missing </Types>".into(),
        }
    })?;
    let mut updated = String::with_capacity(ct_xml.len() + override_tag.len());
    updated.push_str(&ct_xml[..close_idx]);
    updated.push_str(&override_tag);
    updated.push_str(&ct_xml[close_idx..]);
    verify_well_formed_xml(&updated)?;
    Ok((updated, true))
}

fn max_rid_num(xml: &str) -> usize {
    let mut reader = Reader::from_str(xml);
    let mut max_id = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"Id" {
                            let val = String::from_utf8_lossy(&attr.value);
                            if let Some(num) = val.strip_prefix("rId").and_then(|s| s.parse().ok())
                            {
                                max_id = max_id.max(num);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    max_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_prefs_at_255_chars_and_preserves_existing() {
        let long = "a".repeat(600);
        let chunks = chunk_zotero_pref(&long);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].0, "ZOTERO_PREF_1");
        assert_eq!(chunks[0].1.len(), 255);
        assert_eq!(chunks[2].0, "ZOTERO_PREF_3");
        assert_eq!(chunks[2].1.len(), 90);

        let (created, changed) = ensure_zotero_prefs(None, Some("nature"), "sess1234").unwrap();
        assert!(changed);
        assert!(created.contains(r#"name="ZOTERO_PREF_1""#));
        assert!(created.contains("http://www.zotero.org/styles/nature"));

        let (preserved, changed2) =
            ensure_zotero_prefs(Some(&created), Some("apa"), "other").unwrap();
        assert!(!changed2);
        assert_eq!(preserved, created);

        let (bib_marked, b_changed) =
            mark_zotero_has_bibliography(Some(&created), None, "sess1234").unwrap();
        assert!(b_changed);
        let (props, _) = extract_zotero_pref_properties(&bib_marked).unwrap();
        let combined: String = props.iter().map(|(_, _, v)| v.as_str()).collect();
        assert!(combined.contains(r#"hasBibliography="1""#));
        assert!(!combined.contains(r#"hasBibliography="0""#));

        let (bib_again, b_changed2) =
            mark_zotero_has_bibliography(Some(&bib_marked), None, "sess1234").unwrap();
        assert!(!b_changed2);
        assert_eq!(bib_again, bib_marked);

        // Test when ZOTERO_PREF_1 + ZOTERO_PREF_2 span > 255 chars
        let long_style = format!("https://example.org/styles/{}", "x".repeat(200));
        let (long_created, _) =
            ensure_zotero_prefs(None, Some(&long_style), "sessLong").unwrap();
        let (long_marked, long_changed) =
            mark_zotero_has_bibliography(Some(&long_created), None, "sessLong").unwrap();
        assert!(long_changed);
        let (long_props, _) = extract_zotero_pref_properties(&long_marked).unwrap();
        let long_combined: String = long_props.iter().map(|(_, _, v)| v.as_str()).collect();
        assert!(long_combined.contains(r#"hasBibliography="1""#));
        assert!(!long_combined.contains(r#"hasBibliography="0""#));
    }
}
