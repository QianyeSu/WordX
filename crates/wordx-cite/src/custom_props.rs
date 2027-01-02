use std::collections::BTreeMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, PatchSet, escape_xml_attr, escape_xml_text, verify_well_formed_xml};

use crate::CiteError;

/// Parsed Zotero document preferences reconstructed from chunked `ZOTERO_PREF_*`
/// properties in `docProps/custom.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroPrefs {
    #[serde(default)]
    pub data_version: Option<String>,
    #[serde(default)]
    pub zotero_version: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub style_id: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub has_bibliography: Option<bool>,
    #[serde(default)]
    pub delay_citation_updates: Option<bool>,
    #[serde(default)]
    pub automatic_journal_abbreviations: Option<bool>,
    #[serde(default)]
    pub store_references: Option<bool>,
    #[serde(default)]
    pub field_type: Option<String>,
    #[serde(default)]
    pub note_type: Option<String>,
    #[serde(default)]
    pub extra_prefs: BTreeMap<String, String>,
    #[serde(default)]
    pub raw_xml: String,
    #[serde(default)]
    pub chunk_count: usize,
}

/// Partial update specification for `write_zotero_prefs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroPrefsPatch {
    #[serde(default)]
    pub style_id: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub has_bibliography: Option<bool>,
    #[serde(default)]
    pub delay_citation_updates: Option<bool>,
    #[serde(default)]
    pub automatic_journal_abbreviations: Option<bool>,
    #[serde(default)]
    pub store_references: Option<bool>,
    #[serde(default)]
    pub field_type: Option<String>,
    #[serde(default)]
    pub note_type: Option<String>,
}

/// Citation-related metadata discovered inside `customXml/item*.xml` parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomXmlCiteMetadata {
    pub part_path: String,
    pub root_tag: String,
    pub is_zotero: bool,
    #[serde(default)]
    pub style_id: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub raw_snippet: String,
}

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
        if let Some(info) = inspect_properties_container(existing)? {
            let max_pid = max_property_pid(existing);
            let pref_xml = default_zotero_pref_xml(style_id, session_id);
            let chunks = chunk_zotero_pref(&pref_xml);
            let props_xml = render_property_elements_with_prefix(
                &chunks,
                max_pid + 1,
                &info.prop_prefix,
                &info.vt_prefix,
            );
            let updated = insert_properties_into_xml(existing, &[], &props_xml, &info)?;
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

    let full_pref_raw: String = pref_entries
        .iter()
        .map(|(_, _, val)| val.as_str())
        .collect();
    let (full_pref, was_empty) = if full_pref_raw.trim().is_empty() {
        (default_zotero_pref_xml(style_id, session_id), true)
    } else {
        (full_pref_raw, false)
    };
    let (updated_pref, pref_changed) = set_has_bibliography_flag(&full_pref);
    if !pref_changed && !was_empty {
        let created_new = existing_custom_xml.is_none();
        return Ok((base_xml, created_new));
    }

    let info = inspect_properties_container(&base_xml)?.ok_or_else(|| {
        wordx_span::SpanError::XmlParse {
            offset: base_xml.len(),
            detail: "missing </Properties> in docProps/custom.xml".into(),
        }
    })?;
    let chunks = chunk_zotero_pref(&updated_pref);
    let new_props = render_property_elements_with_prefix(
        &chunks,
        max_other_pid + 1,
        &info.prop_prefix,
        &info.vt_prefix,
    );
    let delete_spans: Vec<ByteSpan> = pref_entries.iter().map(|(_, sp, _)| *sp).collect();
    let updated = insert_properties_into_xml(&base_xml, &delete_spans, &new_props, &info)?;
    verify_well_formed_xml(&updated)?;
    Ok((updated, true))
}

fn parse_bool_pref(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Parses an assembled `ZOTERO_PREF_*` inner XML payload (`<data ...>...</data>`) into
/// structured `ZoteroPrefs`.
pub fn parse_zotero_pref_xml(pref_xml: &str, chunk_count: usize) -> Result<ZoteroPrefs, CiteError> {
    let mut reader = Reader::from_str(pref_xml);
    reader.config_mut().trim_text(false);

    let mut out = ZoteroPrefs {
        raw_xml: pref_xml.to_string(),
        chunk_count,
        ..Default::default()
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(CiteError::BibParse(format!("invalid ZOTERO_PREF XML: {e}")));
            }
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => match e.local_name().as_ref() {
                "data" => {
                    for attr in e.attributes().flatten() {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        match attr.key.local_name().as_ref() {
                            "data-version" => out.data_version = Some(val),
                            "zotero-version" => out.zotero_version = Some(val),
                            _ => {}
                        }
                    }
                }
                "session" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.local_name().as_ref() == "id" {
                            let val = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map(|c| c.into_owned())
                                .unwrap_or_else(|_| attr.value.to_string());
                            out.session_id = Some(val);
                        }
                    }
                }
                "style" => {
                    for attr in e.attributes().flatten() {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        match attr.key.local_name().as_ref() {
                            "id" => out.style_id = Some(val),
                            "locale" => out.locale = Some(val),
                            "hasBibliography" => out.has_bibliography = parse_bool_pref(&val),
                            _ => {}
                        }
                    }
                }
                "pref" => {
                    let mut name = None;
                    let mut value = None;
                    for attr in e.attributes().flatten() {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        match attr.key.local_name().as_ref() {
                            "name" => name = Some(val),
                            "value" => value = Some(val),
                            _ => {}
                        }
                    }
                    if let (Some(k), Some(v)) = (name, value) {
                        match k.as_str() {
                            "delayCitationUpdates" => {
                                out.delay_citation_updates = parse_bool_pref(&v);
                            }
                            "automaticJournalAbbreviations" => {
                                out.automatic_journal_abbreviations = parse_bool_pref(&v);
                            }
                            "storeReferences" => {
                                out.store_references = parse_bool_pref(&v);
                            }
                            "fieldType" => out.field_type = Some(v),
                            "noteType" => out.note_type = Some(v),
                            _ => {
                                out.extra_prefs.insert(k, v);
                            }
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    Ok(out)
}

/// Reads and reassembles `ZOTERO_PREF_1..N` from `docProps/custom.xml` (if present).
pub fn read_zotero_prefs(
    existing_custom_xml: Option<&str>,
) -> Result<Option<ZoteroPrefs>, CiteError> {
    let Some(xml) = existing_custom_xml else {
        return Ok(None);
    };
    let (pref_entries, _) = extract_zotero_pref_properties(xml)?;
    if pref_entries.is_empty() {
        return Ok(None);
    }
    let full_pref: String = pref_entries
        .iter()
        .map(|(_, _, val)| val.as_str())
        .collect();
    let parsed = parse_zotero_pref_xml(&full_pref, pref_entries.len())?;
    Ok(Some(parsed))
}

/// Creates or updates `ZOTERO_PREF_*` entries in `docProps/custom.xml` using 255-character
/// chunking while preserving non-Zotero custom properties and untouched Zotero attributes.
pub fn write_zotero_prefs(
    existing_custom_xml: Option<&str>,
    patch: &ZoteroPrefsPatch,
    session_id: &str,
) -> Result<(String, ZoteroPrefs, bool), CiteError> {
    let created_base =
        existing_custom_xml.is_none() || existing_custom_xml.is_some_and(|x| !has_zotero_pref(x));
    let base_xml = match existing_custom_xml {
        Some(existing) if has_zotero_pref(existing) => existing.to_string(),
        Some(existing) => {
            ensure_zotero_prefs(Some(existing), patch.style_id.as_deref(), session_id)?.0
        }
        None => ensure_zotero_prefs(None, patch.style_id.as_deref(), session_id)?.0,
    };

    let (pref_entries, max_other_pid) = extract_zotero_pref_properties(&base_xml)?;
    if pref_entries.is_empty() {
        return Err(CiteError::BibParse(
            "failed to locate ZOTERO_PREF_* entries in docProps/custom.xml".into(),
        ));
    }

    let full_pref_raw: String = pref_entries
        .iter()
        .map(|(_, _, val)| val.as_str())
        .collect();
    let (full_pref, was_empty) = if full_pref_raw.trim().is_empty() {
        (
            default_zotero_pref_xml(patch.style_id.as_deref(), session_id),
            true,
        )
    } else {
        (full_pref_raw, false)
    };
    let updated_pref = apply_patch_to_zotero_pref_xml(&full_pref, patch)?;
    verify_well_formed_xml(&updated_pref)?;

    if !created_base && !was_empty && updated_pref == full_pref {
        let parsed = parse_zotero_pref_xml(&full_pref, pref_entries.len())?;
        return Ok((base_xml, parsed, false));
    }

    let info = inspect_properties_container(&base_xml)?.ok_or_else(|| {
        wordx_span::SpanError::XmlParse {
            offset: base_xml.len(),
            detail: "missing </Properties> in docProps/custom.xml".into(),
        }
    })?;
    let chunks = chunk_zotero_pref(&updated_pref);
    let chunk_count = chunks.len();
    let new_props = render_property_elements_with_prefix(
        &chunks,
        max_other_pid + 1,
        &info.prop_prefix,
        &info.vt_prefix,
    );
    let delete_spans: Vec<ByteSpan> = pref_entries.iter().map(|(_, sp, _)| *sp).collect();
    let updated = insert_properties_into_xml(&base_xml, &delete_spans, &new_props, &info)?;
    verify_well_formed_xml(&updated)?;

    let parsed = parse_zotero_pref_xml(&updated_pref, chunk_count)?;
    Ok((updated, parsed, true))
}

fn apply_patch_to_zotero_pref_xml(
    pref_xml: &str,
    patch: &ZoteroPrefsPatch,
) -> Result<String, CiteError> {
    let mut reader = Reader::from_str(pref_xml);
    reader.config_mut().trim_text(false);

    let mut style_span: Option<ByteSpan> = None;
    let mut style_attrs: Vec<(String, String)> = Vec::new();
    let mut style_empty = true;

    let mut prefs_span: Option<ByteSpan> = None;
    let mut prefs_start: Option<usize> = None;
    let mut pref_items: Vec<(String, String)> = Vec::new();
    let mut in_prefs = false;

    let mut data_close_pos: Option<usize> = None;
    let mut data_empty_close: Option<(ByteSpan, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| CiteError::BibParse(format!("invalid ZOTERO_PREF XML: {e}")))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                match e.local_name().as_ref() {
                    "data"
                        if is_empty && data_empty_close.is_none() && data_close_pos.is_none() =>
                    {
                        if let Some(rel_slash) = pref_xml[ev_start..ev_end].rfind("/>") {
                            data_empty_close = Some((
                                ByteSpan {
                                    start: ev_start + rel_slash,
                                    end: ev_end,
                                },
                                e.name().as_ref().to_string(),
                            ));
                        }
                    }
                    "style" if style_span.is_none() => {
                        style_empty = is_empty;
                        style_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        for attr in e.attributes().flatten() {
                            let k = attr.key.as_ref().to_string();
                            let v = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map(|c| c.into_owned())
                                .unwrap_or_else(|_| attr.value.to_string());
                            style_attrs.push((k, v));
                        }
                    }
                    "prefs" if prefs_span.is_none() => {
                        if is_empty {
                            prefs_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        } else {
                            prefs_start = Some(ev_start);
                            in_prefs = true;
                        }
                    }
                    "pref" if in_prefs => {
                        let mut k_opt = None;
                        let mut v_opt = None;
                        for attr in e.attributes().flatten() {
                            let v = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map(|c| c.into_owned())
                                .unwrap_or_else(|_| attr.value.to_string());
                            match attr.key.local_name().as_ref() {
                                "name" => k_opt = Some(v),
                                "value" => v_opt = Some(v),
                                _ => {}
                            }
                        }
                        if let (Some(k), Some(v)) = (k_opt, v_opt) {
                            pref_items.push((k, v));
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => match e.local_name().as_ref() {
                "prefs" if in_prefs => {
                    if let Some(st) = prefs_start.take() {
                        prefs_span = Some(ByteSpan {
                            start: st,
                            end: ev_end,
                        });
                    }
                    in_prefs = false;
                }
                "data" => data_close_pos = Some(ev_start),
                _ => {}
            },
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    let mut insert_at_close = String::new();

    // 1. Update <style .../> if style_id, locale, or has_bibliography is patched
    let mut style_updates: Vec<(&str, String)> = Vec::new();
    if let Some(ref st) = patch.style_id {
        let clean = st.trim();
        if !clean.is_empty() {
            style_updates.push(("id", normalize_style_uri(clean)));
        }
    }
    if let Some(ref loc) = patch.locale {
        let clean = loc.trim();
        if !clean.is_empty() {
            style_updates.push(("locale", clean.to_string()));
        }
    }
    if let Some(hb) = patch.has_bibliography {
        style_updates.push(("hasBibliography", if hb { "1" } else { "0" }.to_string()));
    }

    if !style_updates.is_empty() {
        if let Some(sp) = style_span {
            for (uk, uv) in style_updates {
                if let Some((_, existing_val)) = style_attrs.iter_mut().find(|(k, _)| k == uk) {
                    *existing_val = uv;
                } else {
                    style_attrs.push((uk.to_string(), uv));
                }
            }
            let mut rebuilt = String::from("<style");
            for (k, v) in &style_attrs {
                rebuilt.push_str(&format!(r#" {k}="{}""#, escape_xml_attr(v)));
            }
            if style_empty {
                rebuilt.push_str("/>");
            } else {
                rebuilt.push('>');
            }
            patches.replace(sp, rebuilt);
        } else if data_close_pos.is_some() || data_empty_close.is_some() {
            insert_at_close.push_str("<style");
            for (uk, uv) in style_updates {
                insert_at_close.push_str(&format!(r#" {uk}="{}""#, escape_xml_attr(&uv)));
            }
            insert_at_close.push_str("/>");
        }
    }

    // 2. Update <prefs><pref name="..." value="..."/></prefs>
    let mut pref_updates: Vec<(&str, String)> = Vec::new();
    if let Some(v) = patch.delay_citation_updates {
        pref_updates.push((
            "delayCitationUpdates",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(v) = patch.automatic_journal_abbreviations {
        pref_updates.push((
            "automaticJournalAbbreviations",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(v) = patch.store_references {
        pref_updates.push((
            "storeReferences",
            if v { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(ref ft) = patch.field_type {
        let clean = ft.trim();
        if !clean.is_empty() {
            pref_updates.push(("fieldType", clean.to_string()));
        }
    }
    if let Some(ref nt) = patch.note_type {
        let clean = nt.trim();
        if !clean.is_empty() {
            pref_updates.push(("noteType", clean.to_string()));
        }
    }

    if !pref_updates.is_empty() {
        for (pk, pv) in pref_updates {
            if let Some((_, existing_val)) = pref_items.iter_mut().find(|(k, _)| k == pk) {
                *existing_val = pv;
            } else {
                pref_items.push((pk.to_string(), pv));
            }
        }
        let mut rebuilt = String::from("<prefs>");
        for (k, v) in &pref_items {
            rebuilt.push_str(&format!(
                r#"<pref name="{}" value="{}"/>"#,
                escape_xml_attr(k),
                escape_xml_attr(v)
            ));
        }
        rebuilt.push_str("</prefs>");

        if let Some(sp) = prefs_span {
            patches.replace(sp, rebuilt);
        } else if data_close_pos.is_some() || data_empty_close.is_some() {
            insert_at_close.push_str(&rebuilt);
        }
    }

    if !insert_at_close.is_empty() {
        if let Some(ins) = data_close_pos {
            patches.insert_at(ins, insert_at_close);
        } else if let Some((slash_span, data_qname)) = data_empty_close {
            patches.replace(slash_span, format!(">{insert_at_close}</{data_qname}>"));
        }
    }

    Ok(patches.apply(pref_xml)?)
}

/// Inspects `customXml/item*.xml` parts for Zotero/citation metadata.
pub fn inspect_custom_xml_zotero_metadata(
    custom_xml_parts: &[(&str, &str)],
) -> Vec<CustomXmlCiteMetadata> {
    let mut out = Vec::new();
    for &(part_path, xml) in custom_xml_parts {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);
        let mut root_tag = String::new();
        let mut style_id = None;
        let mut locale = None;
        let mut is_zotero = xml.contains("zotero") || xml.contains("ZOTERO_");

        loop {
            match reader.read_event() {
                Ok(Event::Eof) | Err(_) => break,
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                    let qn = e.name().as_ref().to_string();
                    if root_tag.is_empty() {
                        root_tag = qn.clone();
                    }
                    let lname = e.local_name();
                    if lname.as_ref() == "data" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == "zotero-version" {
                                is_zotero = true;
                            }
                        }
                    } else if lname.as_ref() == "style" {
                        for attr in e.attributes().flatten() {
                            let val = attr.value.to_string();
                            match attr.key.local_name().as_ref() {
                                "id" => style_id = Some(val),
                                "locale" => locale = Some(val),
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let raw_snippet: String = xml.trim().chars().take(240).collect();
        out.push(CustomXmlCiteMetadata {
            part_path: part_path.to_string(),
            root_tag,
            is_zotero,
            style_id,
            locale,
            raw_snippet,
        });
    }
    out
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
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == "property" => {
                let mut pid = 0i64;
                let mut pref_num = None;
                for attr in e.attributes().flatten() {
                    let val = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    match attr.key.local_name().as_ref() {
                        "pid" => {
                            if let Ok(p) = val.parse::<i64>() {
                                pid = p;
                            }
                        }
                        "name" => {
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
            Event::Empty(ref e) if e.local_name().as_ref() == "property" => {
                let mut pid = 0i64;
                let mut pref_num = None;
                for attr in e.attributes().flatten() {
                    let val = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    match attr.key.local_name().as_ref() {
                        "pid" => {
                            if let Ok(p) = val.parse::<i64>() {
                                pid = p;
                            }
                        }
                        "name" => {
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
                if let Some(num) = pref_num {
                    entries.push((
                        num,
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        String::new(),
                    ));
                } else {
                    max_other_pid = max_other_pid.max(pid);
                }
            }
            Event::Start(ref e) if active_prop.is_some() && e.local_name().as_ref() == "lpwstr" => {
                in_lpwstr = true;
            }
            Event::Text(ref e) if in_lpwstr => {
                if let Some((_, _, _, ref mut buf)) = active_prop {
                    buf.push_str(&e.xml10_content());
                }
            }
            Event::GeneralRef(ref e) if in_lpwstr => {
                if let Some((_, _, _, ref mut buf)) = active_prop
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    buf.push_str(&t);
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == "lpwstr" => {
                in_lpwstr = false;
            }
            Event::End(ref e) if e.local_name().as_ref() == "property" => {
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

struct PropertiesContainerInfo {
    prop_prefix: String,
    vt_prefix: String,
    has_vt_ns: bool,
    open_tag_gt: Option<usize>,
    close_idx: Option<usize>,
    empty_tag_end: Option<(ByteSpan, String)>,
}

fn inspect_properties_container(xml: &str) -> Result<Option<PropertiesContainerInfo>, CiteError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut prop_prefix = String::new();
    let mut vt_prefix = "vt".to_string();
    let mut has_vt_ns = false;
    let mut open_tag_gt = None;
    let mut close_idx = None;
    let mut empty_tag_end = None;
    let mut depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if depth == 0 && e.local_name().as_ref() == "Properties" => {
                let qname = e.name().as_ref().to_string();
                if let Some((pfx, _)) = qname.split_once(':') {
                    prop_prefix = format!("{pfx}:");
                }
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref();
                    if let Some(p) = k.strip_prefix("xmlns:") {
                        let v = attr.value.as_ref();
                        if v.contains("docPropsVTypes") {
                            vt_prefix = p.to_string();
                            has_vt_ns = true;
                        }
                    }
                }
                if xml.get(..ev_end).is_some_and(|s| s.ends_with('>')) {
                    open_tag_gt = Some(ev_end - 1);
                }
                depth = 1;
            }
            Event::Empty(ref e) if depth == 0 && e.local_name().as_ref() == "Properties" => {
                let qname = e.name().as_ref().to_string();
                if let Some((pfx, _)) = qname.split_once(':') {
                    prop_prefix = format!("{pfx}:");
                }
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref();
                    if let Some(p) = k.strip_prefix("xmlns:") {
                        let v = attr.value.as_ref();
                        if v.contains("docPropsVTypes") {
                            vt_prefix = p.to_string();
                            has_vt_ns = true;
                        }
                    }
                }
                if xml.get(..ev_end).is_some_and(|s| s.ends_with("/>")) {
                    empty_tag_end = Some((
                        ByteSpan {
                            start: ev_end - 2,
                            end: ev_end,
                        },
                        qname,
                    ));
                }
                break;
            }
            Event::Start(_) if depth > 0 => depth += 1,
            Event::End(ref e) if depth > 0 => {
                depth -= 1;
                if depth == 0 && e.local_name().as_ref() == "Properties" {
                    close_idx = Some(ev_start);
                    break;
                }
            }
            _ => {}
        }
    }

    if close_idx.is_none() && empty_tag_end.is_none() {
        return Ok(None);
    }
    Ok(Some(PropertiesContainerInfo {
        prop_prefix,
        vt_prefix,
        has_vt_ns,
        open_tag_gt,
        close_idx,
        empty_tag_end,
    }))
}

fn insert_properties_into_xml(
    xml: &str,
    delete_spans: &[ByteSpan],
    new_props: &str,
    info: &PropertiesContainerInfo,
) -> Result<String, CiteError> {
    let mut patches = PatchSet::new();
    for &sp in delete_spans {
        patches.delete(sp);
    }
    let vt_ns_decl = if info.has_vt_ns {
        ""
    } else {
        r#" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes""#
    };
    if let Some(close_idx) = info.close_idx {
        if !vt_ns_decl.is_empty()
            && let Some(gt_idx) = info.open_tag_gt
            && gt_idx < close_idx
        {
            patches.insert_at(gt_idx, vt_ns_decl.to_string());
        }
        patches.insert_at(close_idx, new_props.to_string());
    } else if let Some((slash_span, ref qname)) = info.empty_tag_end {
        patches.replace(slash_span, format!("{vt_ns_decl}>{new_props}</{qname}>"));
    } else {
        return Err(wordx_span::SpanError::XmlParse {
            offset: xml.len(),
            detail: "missing </Properties> in docProps/custom.xml".into(),
        }
        .into());
    }
    Ok(patches.apply(xml)?)
}

fn set_has_bibliography_flag(pref_xml: &str) -> (String, bool) {
    let mut reader = Reader::from_str(pref_xml);
    reader.config_mut().trim_text(false);
    let mut style_found = false;
    let mut already_one = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "style" =>
            {
                style_found = true;
                for attr in e.attributes().flatten() {
                    if attr.key.local_name().as_ref() == "hasBibliography" {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        if val.trim() == "1" {
                            already_one = true;
                        }
                    }
                }
                break;
            }
            _ => {}
        }
    }

    if !style_found || already_one {
        return (pref_xml.to_string(), false);
    }

    let patch = ZoteroPrefsPatch {
        has_bibliography: Some(true),
        ..Default::default()
    };
    match apply_patch_to_zotero_pref_xml(pref_xml, &patch) {
        Ok(updated) if updated != pref_xml => (updated, true),
        _ => (pref_xml.to_string(), false),
    }
}

fn has_zotero_pref(xml: &str) -> bool {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return false,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "property" =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.local_name().as_ref() == "name" {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        if val
                            .strip_prefix("ZOTERO_PREF_")
                            .and_then(|s| s.parse::<usize>().ok())
                            .is_some()
                        {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn max_property_pid(xml: &str) -> i64 {
    let mut reader = Reader::from_str(xml);
    let mut max_pid = 1i64;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "property" {
                    for attr in e.attributes().flatten() {
                        if attr.key.local_name().as_ref() == "pid"
                            && let Ok(v) = attr.value.parse::<i64>()
                        {
                            max_pid = max_pid.max(v);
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

pub(crate) fn render_property_elements(chunks: &[(String, String)], start_pid: i64) -> String {
    render_property_elements_with_prefix(chunks, start_pid, "", "vt")
}

fn render_property_elements_with_prefix(
    chunks: &[(String, String)],
    start_pid: i64,
    prop_prefix: &str,
    vt_prefix: &str,
) -> String {
    let mut out = String::new();
    for (idx, (name, val)) in chunks.iter().enumerate() {
        let pid = start_pid + idx as i64;
        out.push_str(&format!(
            r#"<{prop_prefix}property fmtid="{CUSTOM_PROPS_FMTID}" pid="{pid}" name="{}"><{vt_prefix}:lpwstr>{}</{vt_prefix}:lpwstr></{prop_prefix}property>"#,
            escape_xml_attr(name),
            escape_xml_text(val)
        ));
    }
    out
}

/// Surgically removes every Zotero custom property element (`ZOTERO_PREF`,
/// `ZOTERO_PREF_*`, and `ZOTERO_BREF_*`) from `docProps/custom.xml` via
/// [`PatchSet`], returning `(custom_xml.to_string(), 0)` untouched if none exist.
pub fn remove_zotero_prefs(custom_xml: &str) -> Result<(String, usize), CiteError> {
    if !custom_xml.contains("ZOTERO_PREF") && !custom_xml.contains("ZOTERO_BREF_") {
        return Ok((custom_xml.to_string(), 0));
    }

    let mut reader = Reader::from_str(custom_xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut removed = 0usize;
    let mut prop_depth = 0usize;
    let mut active_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == "property" => {
                if prop_depth == 0 && has_zotero_prop_name(e) {
                    active_start = Some(ev_start);
                }
                prop_depth += 1;
            }
            Event::Empty(ref e) if e.local_name().as_ref() == "property" => {
                if prop_depth == 0 && has_zotero_prop_name(e) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    removed += 1;
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == "property" => {
                prop_depth = prop_depth.saturating_sub(1);
                if prop_depth == 0
                    && let Some(start) = active_start.take()
                {
                    patches.delete(ByteSpan { start, end: ev_end });
                    removed += 1;
                }
            }
            _ => {}
        }
    }

    if removed == 0 {
        return Ok((custom_xml.to_string(), 0));
    }

    let updated = patches.apply(custom_xml)?;
    Ok((updated, removed))
}

fn is_zotero_custom_prop_name(name: &str) -> bool {
    name == "ZOTERO_PREF" || name.starts_with("ZOTERO_PREF_") || name.starts_with("ZOTERO_BREF_")
}

fn has_zotero_prop_name(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "name" {
            return match attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                Ok(cow) => is_zotero_custom_prop_name(cow.as_ref()),
                Err(_) => is_zotero_custom_prop_name(attr.value.as_ref()),
            };
        }
    }
    false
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
    let close_idx =
        rels_xml
            .rfind("</Relationships>")
            .ok_or_else(|| wordx_span::SpanError::XmlParse {
                offset: rels_xml.len(),
                detail: "missing </Relationships>".into(),
            })?;
    let mut updated = String::with_capacity(rels_xml.len() + rel_tag.len());
    updated.push_str(&rels_xml[..close_idx]);
    updated.push_str(&rel_tag);
    updated.push_str(&rels_xml[close_idx..]);
    verify_well_formed_xml(&updated)?;
    Ok((updated, true))
}

/// Ensures `[Content_Types].xml` declares `<Override PartName="/docProps/custom.xml" .../>`.
pub fn ensure_custom_props_in_content_types(ct_xml: &str) -> Result<(String, bool), CiteError> {
    if ct_xml.contains("/docProps/custom.xml") {
        return Ok((ct_xml.to_string(), false));
    }
    let override_tag = format!(
        r#"<Override PartName="/docProps/custom.xml" ContentType="{CUSTOM_PROPS_CONTENT_TYPE}"/>"#
    );
    let close_idx = ct_xml
        .rfind("</Types>")
        .ok_or_else(|| wordx_span::SpanError::XmlParse {
            offset: ct_xml.len(),
            detail: "missing </Types>".into(),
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
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Id"
                            && let Some(num) =
                                attr.value.strip_prefix("rId").and_then(|s| s.parse().ok())
                        {
                            max_id = max_id.max(num);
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
        let (long_created, _) = ensure_zotero_prefs(None, Some(&long_style), "sessLong").unwrap();
        let (long_marked, long_changed) =
            mark_zotero_has_bibliography(Some(&long_created), None, "sessLong").unwrap();
        assert!(long_changed);
        let (long_props, _) = extract_zotero_pref_properties(&long_marked).unwrap();
        let long_combined: String = long_props.iter().map(|(_, _, v)| v.as_str()).collect();
        assert!(long_combined.contains(r#"hasBibliography="1""#));
        assert!(!long_combined.contains(r#"hasBibliography="0""#));
    }

    #[test]
    fn reads_and_writes_zotero_prefs_preserving_chunking_and_custom_props() {
        let initial = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ProjectCode"><vt:lpwstr>PROJ-9</vt:lpwstr></property>"#,
            r#"</Properties>"#,
        );

        let patch = ZoteroPrefsPatch {
            style_id: Some("apa".to_string()),
            locale: Some("zh-CN".to_string()),
            has_bibliography: Some(true),
            delay_citation_updates: Some(true),
            automatic_journal_abbreviations: Some(false),
            store_references: Some(true),
            field_type: Some("Field".to_string()),
            note_type: Some("0".to_string()),
        };

        let (updated, prefs, changed) =
            write_zotero_prefs(Some(initial), &patch, "sessABC1").unwrap();
        assert!(changed);
        verify_well_formed_xml(&updated).unwrap();
        // Preserve unrelated custom property
        assert!(updated.contains(r#"name="ProjectCode""#));
        assert!(updated.contains("PROJ-9"));

        assert_eq!(
            prefs.style_id.as_deref(),
            Some("http://www.zotero.org/styles/apa")
        );
        assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
        assert_eq!(prefs.has_bibliography, Some(true));
        assert_eq!(prefs.delay_citation_updates, Some(true));
        assert_eq!(prefs.automatic_journal_abbreviations, Some(false));
        assert_eq!(prefs.store_references, Some(true));
        assert_eq!(prefs.field_type.as_deref(), Some("Field"));
        assert_eq!(prefs.note_type.as_deref(), Some("0"));
        assert!(prefs.chunk_count >= 2); // >255 chars chunked cleanly across ZOTERO_PREF_1..N

        let reread = read_zotero_prefs(Some(&updated)).unwrap().unwrap();
        assert_eq!(reread, prefs);

        // Idempotent second write with identical patch
        let (again, prefs2, changed2) =
            write_zotero_prefs(Some(&updated), &patch, "sessOther").unwrap();
        assert!(!changed2);
        assert_eq!(again, updated);
        assert_eq!(prefs2, prefs);

        // Update only locale while keeping all other prefs intact
        let patch_loc = ZoteroPrefsPatch {
            locale: Some("en-US".to_string()),
            ..Default::default()
        };
        let (updated_loc, prefs_loc, changed_loc) =
            write_zotero_prefs(Some(&updated), &patch_loc, "sessOther").unwrap();
        assert!(changed_loc);
        verify_well_formed_xml(&updated_loc).unwrap();
        assert_eq!(prefs_loc.locale.as_deref(), Some("en-US"));
        assert_eq!(prefs_loc.delay_citation_updates, Some(true));
        assert_eq!(prefs_loc.store_references, Some(true));
        assert_eq!(
            prefs_loc.style_id.as_deref(),
            Some("http://www.zotero.org/styles/apa")
        );

        let custom_items = inspect_custom_xml_zotero_metadata(&[(
            "customXml/item1.xml",
            r#"<data zotero-version="7.0"><style id="http://www.zotero.org/styles/nature" locale="en-US"/></data>"#,
        )]);
        assert_eq!(custom_items.len(), 1);
        assert!(custom_items[0].is_zotero);
        assert_eq!(
            custom_items[0].style_id.as_deref(),
            Some("http://www.zotero.org/styles/nature")
        );
    }

    #[test]
    fn removes_zotero_prefs_multi_chunk_and_bref_preserving_other_props() {
        let xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ProjectCode"><vt:lpwstr>PROJ-9</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="ZOTERO_PREF"><vt:lpwstr>legacy</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="4" name="ZOTERO_PREF_1"><vt:lpwstr>chunk1</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="5" name="ZOTERO_PREF_2"><vt:lpwstr>chunk2</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="6" name="ZOTERO_PREF_3"><vt:lpwstr>chunk3</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="7" name="ZOTERO_BREF_abc123"><vt:lpwstr>ref</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="8" name="ReviewerStatus"><vt:lpwstr>Approved</vt:lpwstr></property>"#,
            r#"</Properties>"#,
        );

        let (cleaned, removed) = remove_zotero_prefs(xml).unwrap();
        assert_eq!(removed, 5);
        verify_well_formed_xml(&cleaned).unwrap();
        assert!(!cleaned.contains("ZOTERO_PREF"));
        assert!(!cleaned.contains("ZOTERO_BREF_"));
        assert!(cleaned.contains(r#"name="ProjectCode""#));
        assert!(cleaned.contains("PROJ-9"));
        assert!(cleaned.contains(r#"name="ReviewerStatus""#));
        assert!(cleaned.contains("Approved"));
        assert!(read_zotero_prefs(Some(&cleaned)).unwrap().is_none());
    }

    #[test]
    fn remove_zotero_prefs_is_zero_touch_when_absent() {
        let xml = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
            "<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/custom-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">\n",
            "  <property fmtid=\"{D5CDD505-2E9C-101B-9397-08002B2CF9AE}\" pid=\"2\" name=\"ProjectCode\"><vt:lpwstr>PROJ-9</vt:lpwstr></property>\n",
            "</Properties>\n",
        );

        let (out, removed) = remove_zotero_prefs(xml).unwrap();
        assert_eq!(removed, 0);
        assert_eq!(out, xml);
    }

    #[test]
    fn write_zotero_prefs_coalesces_missing_style_and_prefs_and_expands_self_closing_data() {
        let missing_both = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>&lt;data data-version="3" zotero-version="7.0.0"&gt;&lt;session id="s1"/&gt;&lt;/data&gt;</vt:lpwstr></property>"#,
            r#"</Properties>"#,
        );
        let patch = ZoteroPrefsPatch {
            style_id: Some("nature".to_string()),
            delay_citation_updates: Some(true),
            ..Default::default()
        };
        let (updated, prefs, changed) =
            write_zotero_prefs(Some(missing_both), &patch, "s1").unwrap();
        assert!(changed);
        verify_well_formed_xml(&updated).unwrap();
        assert_eq!(
            prefs.style_id.as_deref(),
            Some("http://www.zotero.org/styles/nature")
        );
        assert_eq!(prefs.delay_citation_updates, Some(true));
        assert_eq!(prefs.session_id.as_deref(), Some("s1"));
        let reread = read_zotero_prefs(Some(&updated)).unwrap().unwrap();
        assert_eq!(reread, prefs);

        let self_closing = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>&lt;data data-version="3" zotero-version="7.0"/&gt;</vt:lpwstr></property>"#,
            r#"</Properties>"#,
        );
        let (unchanged_xml, unchanged_prefs, unchanged_flag) =
            write_zotero_prefs(Some(self_closing), &ZoteroPrefsPatch::default(), "s1").unwrap();
        assert!(!unchanged_flag);
        assert_eq!(unchanged_xml, self_closing);
        assert_eq!(unchanged_prefs.style_id, None);

        let (expanded_xml, expanded_prefs, expanded_flag) =
            write_zotero_prefs(Some(self_closing), &patch, "s1").unwrap();
        assert!(expanded_flag);
        verify_well_formed_xml(&expanded_xml).unwrap();
        assert_eq!(
            expanded_prefs.style_id.as_deref(),
            Some("http://www.zotero.org/styles/nature")
        );
        assert_eq!(expanded_prefs.delay_citation_updates, Some(true));
        let expanded_reread = read_zotero_prefs(Some(&expanded_xml)).unwrap().unwrap();
        assert_eq!(expanded_reread, expanded_prefs);
    }
}
