use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, PatchSet, SpanError};

const POST_TRACK_REVISIONS: &[&str] = &[
    "doNotTrackMoves",
    "doNotTrackFormatting",
    "documentProtection",
    "autoFormatOverride",
    "styleLockTheme",
    "styleLockQFSet",
    "defaultTabStop",
    "autoHyphenation",
    "consecutiveHyphenLimit",
    "hyphenationZone",
    "doNotHyphenateCaps",
    "showEnvelope",
    "summaryLength",
    "clickAndTypeStyle",
    "defaultTableStyle",
    "evenAndOddHeaders",
    "bookFoldRevPrinting",
    "bookFoldPrinting",
    "bookFoldPrintingSheets",
    "drawingGridHorizontalSpacing",
    "drawingGridVerticalSpacing",
    "displayHorizontalDrawingGridEvery",
    "displayVerticalDrawingGridEvery",
    "doNotUseMarginsForDrawingGridOrigin",
    "drawingGridHorizontalOrigin",
    "drawingGridVerticalOrigin",
    "doNotShadeFormData",
    "noPunctuationKerning",
    "characterSpacingControl",
    "printTwoOnOne",
    "strictFirstAndLastChars",
    "noLineBreaksAfter",
    "noLineBreaksBefore",
    "savePreviewPicture",
    "doNotValidateAgainstSchema",
    "saveInvalidXml",
    "ignoreMixedContent",
    "alwaysShowPlaceholderText",
    "doNotDemarcateInvalidXml",
    "saveXmlDataOnly",
    "useXSLTWhenSaving",
    "saveThroughXslt",
    "showXMLTags",
    "alwaysMergeEmptyNamespace",
    "updateFields",
    "hdrShapeDefaults",
    "footnotePr",
    "endnotePr",
    "compat",
    "docVars",
    "rsids",
    "mathPr",
    "uiCompat97To2003",
    "attachedSchema",
    "themeFontLang",
    "clrSchemeMapping",
    "doNotIncludeSubdocsInStats",
    "doNotAutoCompressPictures",
    "compatSetting",
    "decimalSymbol",
    "listSeparator",
    "docId",
    "chartTrackingRefBased",
];

const POST_EVEN_AND_ODD_HEADERS: &[&str] = &[
    "bookFoldRevPrinting",
    "bookFoldPrinting",
    "bookFoldPrintingSheets",
    "drawingGridHorizontalSpacing",
    "drawingGridVerticalSpacing",
    "displayHorizontalDrawingGridEvery",
    "displayVerticalDrawingGridEvery",
    "doNotUseMarginsForDrawingGridOrigin",
    "drawingGridHorizontalOrigin",
    "drawingGridVerticalOrigin",
    "doNotShadeFormData",
    "noPunctuationKerning",
    "characterSpacingControl",
    "printTwoOnOne",
    "strictFirstAndLastChars",
    "noLineBreaksAfter",
    "noLineBreaksBefore",
    "savePreviewPicture",
    "doNotValidateAgainstSchema",
    "saveInvalidXml",
    "ignoreMixedContent",
    "alwaysShowPlaceholderText",
    "doNotDemarcateInvalidXml",
    "saveXmlDataOnly",
    "useXSLTWhenSaving",
    "saveThroughXslt",
    "showXMLTags",
    "alwaysMergeEmptyNamespace",
    "updateFields",
    "hdrShapeDefaults",
    "footnotePr",
    "endnotePr",
    "compat",
    "docVars",
    "rsids",
    "mathPr",
    "uiCompat97To2003",
    "attachedSchema",
    "themeFontLang",
    "clrSchemeMapping",
    "doNotIncludeSubdocsInStats",
    "doNotAutoCompressPictures",
    "compatSetting",
    "decimalSymbol",
    "listSeparator",
    "docId",
    "chartTrackingRefBased",
];

const POST_UPDATE_FIELDS: &[&str] = &[
    "hdrShapeDefaults",
    "footnotePr",
    "endnotePr",
    "compat",
    "docVars",
    "rsids",
    "mathPr",
    "uiCompat97To2003",
    "attachedSchema",
    "themeFontLang",
    "clrSchemeMapping",
    "doNotIncludeSubdocsInStats",
    "doNotAutoCompressPictures",
    "compatSetting",
    "decimalSymbol",
    "listSeparator",
    "docId",
    "chartTrackingRefBased",
];

const POST_COMPAT: &[&str] = &[
    "docVars",
    "rsids",
    "mathPr",
    "uiCompat97To2003",
    "attachedSchema",
    "themeFontLang",
    "clrSchemeMapping",
    "doNotIncludeSubdocsInStats",
    "doNotAutoCompressPictures",
    "compatSetting",
    "decimalSymbol",
    "listSeparator",
    "docId",
    "chartTrackingRefBased",
];

const WORD_COMPAT_URI: &str = "http://schemas.microsoft.com/office/word";

/// Parses `<w:compatSetting w:name="compatibilityMode" w:val="..."/>` from `word/settings.xml`.
pub fn parse_compatibility_mode(settings_xml: &str) -> Option<u32> {
    if !settings_xml.contains("compatSetting") {
        return None;
    }
    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth == 0
                    && e.local_name().as_ref() == "compatSetting"
                    && let Some(mode) = extract_compat_mode_from_attrs(e)
                {
                    return Some(mode);
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth == 0
                    && e.local_name().as_ref() == "compatSetting"
                    && let Some(mode) = extract_compat_mode_from_attrs(e)
                {
                    return Some(mode);
                }
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth = fallback_depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    None
}

fn extract_compat_mode_from_attrs(e: &quick_xml::events::BytesStart<'_>) -> Option<u32> {
    let mut is_compat_mode = false;
    let mut val_num: Option<u32> = None;
    for attr in e.attributes().flatten() {
        let local = attr.key.local_name();
        match local.as_ref() {
            "name" if attr.value.trim() == "compatibilityMode" => {
                is_compat_mode = true;
            }
            "val" => {
                val_num = attr.value.trim().parse::<u32>().ok();
            }
            _ => {}
        }
    }
    if is_compat_mode { val_num } else { None }
}

/// Surgically upgrades (or inserts) `<w:compatSetting w:name="compatibilityMode" ... w:val="{target_mode}"/>`
/// in `word/settings.xml`, creating a minimal valid `word/settings.xml` when `settings_xml` is `None`.
///
/// Returns `(updated_xml, previous_mode, changed)`.
pub fn upgrade_compatibility_mode_in_settings(
    settings_xml: Option<&str>,
    target_mode: u32,
) -> Result<(String, Option<u32>, bool), SpanError> {
    let compat_setting_xml = format!(
        r#"<w:compatSetting w:name="compatibilityMode" w:uri="{WORD_COMPAT_URI}" w:val="{target_mode}"/>"#
    );

    let Some(xml) = settings_xml else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat>{compat_setting_xml}</w:compat></w:settings>"#
        );
        return Ok((created, None, true));
    };

    let previous_mode = parse_compatibility_mode(xml);
    if previous_mode == Some(target_mode) {
        return Ok((xml.to_string(), previous_mode, false));
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut in_settings = false;
    let mut depth = 0usize;
    let mut fallback_depth = 0usize;

    let mut compat_setting_span: Option<ByteSpan> = None;
    let mut compat_empty_span: Option<ByteSpan> = None;
    let mut compat_close_pos: Option<usize> = None;
    let mut in_compat = false;
    let mut compat_depth = 0usize;
    let mut insert_compat_pos: Option<usize> = None;
    let mut settings_empty_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if !in_settings && e.local_name().as_ref() == "settings" {
                    in_settings = true;
                    depth = 0;
                } else if in_settings {
                    if depth == 0 && e.local_name().as_ref() == "compat" {
                        in_compat = true;
                        compat_depth = 1;
                    } else if in_compat {
                        if e.local_name().as_ref() == "compatSetting"
                            && is_compat_mode_setting(e)
                            && compat_setting_span.is_none()
                        {
                            compat_setting_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                        compat_depth += 1;
                    } else if depth == 0
                        && insert_compat_pos.is_none()
                        && POST_COMPAT.contains(&e.local_name().as_ref())
                    {
                        insert_compat_pos = Some(ev_start);
                    }
                    depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                if !in_settings && e.local_name().as_ref() == "settings" {
                    settings_empty_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    break;
                } else if in_settings {
                    if depth == 0 && e.local_name().as_ref() == "compat" {
                        compat_empty_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else if in_compat
                        && e.local_name().as_ref() == "compatSetting"
                        && is_compat_mode_setting(e)
                        && compat_setting_span.is_none()
                    {
                        compat_setting_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else if depth == 0
                        && insert_compat_pos.is_none()
                        && POST_COMPAT.contains(&e.local_name().as_ref())
                    {
                        insert_compat_pos = Some(ev_start);
                    }
                }
            }
            Event::End(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 || !in_settings {
                    continue;
                }
                if in_compat {
                    compat_depth = compat_depth.saturating_sub(1);
                    if compat_depth == 0 {
                        in_compat = false;
                        if compat_close_pos.is_none() {
                            compat_close_pos = Some(ev_start);
                        }
                    }
                }
                if depth == 0 && e.local_name().as_ref() == "settings" {
                    if insert_compat_pos.is_none() {
                        insert_compat_pos = Some(ev_start);
                    }
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    if let Some(span) = compat_setting_span {
        let patched_tag = patch_compat_setting_tag(&xml[span.start..span.end], target_mode);
        patches.replace(span, patched_tag);
    } else if let Some(pos) = compat_close_pos {
        patches.insert_at(pos, compat_setting_xml);
    } else if let Some(span) = compat_empty_span {
        let tag = &xml[span.start..span.end];
        let open_prefix = tag
            .strip_suffix("/>")
            .ok_or_else(|| SpanError::XmlParse {
                offset: span.start,
                detail: "malformed self-closing <w:compat/> element".to_string(),
            })?
            .trim_end();
        patches.replace(
            span,
            format!("{open_prefix}>{compat_setting_xml}</w:compat>"),
        );
    } else if let Some(span) = settings_empty_span {
        let tag = &xml[span.start..span.end];
        let open_prefix = tag
            .strip_suffix("/>")
            .ok_or_else(|| SpanError::XmlParse {
                offset: span.start,
                detail: "malformed self-closing <w:settings/> element".to_string(),
            })?
            .trim_end();
        patches.replace(
            span,
            format!("{open_prefix}><w:compat>{compat_setting_xml}</w:compat></w:settings>"),
        );
    } else if let Some(pos) = insert_compat_pos {
        patches.insert_at(pos, format!("<w:compat>{compat_setting_xml}</w:compat>"));
    } else {
        return Err(SpanError::XmlParse {
            offset: 0,
            detail: "missing <w:settings> root element in word/settings.xml".to_string(),
        });
    }

    let updated = patches.apply(xml)?;
    crate::verify_well_formed_xml(&updated)?;
    Ok((updated, previous_mode, true))
}

fn is_compat_mode_setting(e: &quick_xml::events::BytesStart<'_>) -> bool {
    e.attributes().flatten().any(|attr| {
        attr.key.local_name().as_ref() == "name" && attr.value.trim() == "compatibilityMode"
    })
}

fn patch_compat_setting_tag(tag: &str, target_mode: u32) -> String {
    let bytes = tag.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    if i < len && bytes[i] == b'<' {
        i += 1;
    }
    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }

    let mut val_span: Option<(usize, usize)> = None;
    let mut has_uri = false;
    let mut uri_span: Option<(usize, usize, bool)> = None;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let attr_name = &tag[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            continue;
        }
        i += 1;
        let val_start = i;
        while i < len && bytes[i] != quote {
            i += 1;
        }
        if i >= len {
            break;
        }
        let val_end = i;
        i += 1;
        let local = attr_name
            .rsplit_once(':')
            .map(|(_, l)| l)
            .unwrap_or(attr_name);
        if local == "val" {
            val_span = Some((val_start, val_end));
        } else if local == "uri" {
            has_uri = true;
            let empty = tag[val_start..val_end].trim().is_empty();
            uri_span = Some((val_start, val_end, empty));
        }
    }

    let mut patches = PatchSet::new();
    let mode_str = target_mode.to_string();
    if let Some((vs, ve)) = val_span {
        patches.replace(ByteSpan { start: vs, end: ve }, mode_str.clone());
    }
    if let Some((us, ue, is_empty)) = uri_span
        && is_empty
    {
        patches.replace(ByteSpan { start: us, end: ue }, WORD_COMPAT_URI.to_string());
    }

    let mut insert_extra = String::new();
    if !has_uri {
        insert_extra.push_str(&format!(r#" w:uri="{WORD_COMPAT_URI}""#));
    }
    if val_span.is_none() {
        insert_extra.push_str(&format!(r#" w:val="{mode_str}""#));
    }
    if !insert_extra.is_empty() {
        let close_pos = tag.rfind("/>").or_else(|| tag.rfind('>')).unwrap_or(len);
        patches.insert_at(close_pos, insert_extra);
    }

    if patches.is_empty() {
        tag.to_string()
    } else {
        patches.apply(tag).unwrap_or_else(|_| tag.to_string())
    }
}

/// Surgically ensures `<w:trackRevisions/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already enabled, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_track_revisions(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(
        settings_xml,
        "<w:trackRevisions",
        "<w:trackRevisions/>",
        POST_TRACK_REVISIONS,
    )
}

/// Surgically ensures `<w:updateFields w:val="true"/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already present, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_update_fields(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(
        settings_xml,
        "<w:updateFields",
        r#"<w:updateFields w:val="true"/>"#,
        POST_UPDATE_FIELDS,
    )
}

/// Surgically ensures `<w:evenAndOddHeaders/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already enabled, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_even_and_odd_headers(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(
        settings_xml,
        "<w:evenAndOddHeaders",
        "<w:evenAndOddHeaders/>",
        POST_EVEN_AND_ODD_HEADERS,
    )
}

fn ensure_setting_element(
    settings_xml: &str,
    marker: &str,
    element_xml: &str,
    post_elements: &[&str],
) -> Result<Option<String>, SpanError> {
    if settings_xml.contains(marker) {
        return Ok(None);
    }

    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut patch: Option<(ByteSpan, String)> = None;
    let mut in_settings = false;
    let mut depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if !in_settings && e.name().as_ref() == "w:settings" {
                    in_settings = true;
                    depth = 0;
                } else if in_settings {
                    if depth == 0 && post_elements.contains(&e.local_name().as_ref()) {
                        patch = Some((
                            ByteSpan {
                                start: ev_start,
                                end: ev_start,
                            },
                            element_xml.to_string(),
                        ));
                        break;
                    }
                    depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if !in_settings && e.name().as_ref() == "w:settings" {
                    let tag = &settings_xml[ev_start..ev_end];
                    let open_prefix = tag
                        .strip_suffix("/>")
                        .ok_or_else(|| SpanError::XmlParse {
                            offset: ev_start,
                            detail: "malformed self-closing <w:settings/> element".to_string(),
                        })?
                        .trim_end();
                    patch = Some((
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!("{open_prefix}>{element_xml}</w:settings>"),
                    ));
                    break;
                } else if in_settings
                    && depth == 0
                    && post_elements.contains(&e.local_name().as_ref())
                {
                    patch = Some((
                        ByteSpan {
                            start: ev_start,
                            end: ev_start,
                        },
                        element_xml.to_string(),
                    ));
                    break;
                }
            }
            Event::End(ref e) if in_settings => {
                if depth == 0 && e.name().as_ref() == "w:settings" {
                    patch = Some((
                        ByteSpan {
                            start: ev_start,
                            end: ev_start,
                        },
                        element_xml.to_string(),
                    ));
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let Some((span, replacement)) = patch else {
        return Err(SpanError::XmlParse {
            offset: 0,
            detail: "missing <w:settings> root element in word/settings.xml".to_string(),
        });
    };

    let mut patches = PatchSet::new();
    patches.replace(span, replacement);
    let updated = patches.apply(settings_xml)?;
    Ok(Some(updated))
}

/// Surgically removes `<w:updateFields .../>` (self-closing) and
/// `<w:updateFields ...>...</w:updateFields>` (paired) elements from `word/settings.xml`,
/// ignoring XML comments. Returns `Ok(None)` when no `<w:updateFields>` element exists.
pub fn remove_update_fields(settings_xml: &str) -> Result<Option<String>, SpanError> {
    if !settings_xml.contains("updateFields") {
        return Ok(None);
    }

    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut uf_depth = 0usize;
    let mut uf_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if uf_depth == 0 && e.name().as_ref() == "w:updateFields" => {
                patches.delete(ByteSpan {
                    start: ev_start,
                    end: ev_end,
                });
            }
            Event::Start(ref e) if e.name().as_ref() == "w:updateFields" => {
                if uf_depth == 0 {
                    uf_start = ev_start;
                }
                uf_depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == "w:updateFields" && uf_depth > 0 => {
                uf_depth -= 1;
                if uf_depth == 0 {
                    patches.delete(ByteSpan {
                        start: uf_start,
                        end: ev_end,
                    });
                }
            }
            _ => {}
        }
    }

    if uf_depth != 0 {
        return Err(SpanError::XmlParse {
            offset: uf_start,
            detail: "unclosed <w:updateFields> element".to_string(),
        });
    }

    if patches.is_empty() {
        return Ok(None);
    }
    patches.apply(settings_xml).map(Some)
}

/// Surgically removes truthy `w:dirty="true"` / `w:dirty="1"` attributes (single or double
/// quotes, along with their leading whitespace) inside `<w:fldChar ...>` and `<w:fldSimple ...>`
/// start/empty tags. Ignores XML comments and `<w:t>` text, preserves `w:dirty="false"`,
/// and returns `Ok(None)` if no truthy `w:dirty` attribute is present.
pub fn strip_dirty_field_attrs(xml: &str) -> Result<Option<String>, SpanError> {
    if !xml.contains("w:dirty") {
        return Ok(None);
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e)
                if matches!(e.name().as_ref(), "w:fldChar" | "w:fldSimple") =>
            {
                let has_truthy_dirty = e.attributes().flatten().any(|a| {
                    a.key.as_ref() == "w:dirty" && {
                        let v = a.value.trim();
                        v.eq_ignore_ascii_case("true") || v == "1"
                    }
                });
                if has_truthy_dirty {
                    collect_dirty_attr_deletes(&xml[ev_start..ev_end], ev_start, &mut patches);
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok(None);
    }
    patches.apply(xml).map(Some)
}

fn collect_dirty_attr_deletes(tag: &str, base_offset: usize, patches: &mut PatchSet) {
    let bytes = tag.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    if i < len && bytes[i] == b'<' {
        i += 1;
    }
    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }

    while i < len {
        let ws_start = i;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let attr_name = &tag[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            continue;
        }
        i += 1;
        let val_start = i;
        while i < len && bytes[i] != quote {
            i += 1;
        }
        if i >= len {
            break;
        }
        let val = tag[val_start..i].trim();
        i += 1;
        if attr_name == "w:dirty" && (val.eq_ignore_ascii_case("true") || val == "1") {
            patches.delete(ByteSpan {
                start: base_offset + ws_start,
                end: base_offset + i,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify_well_formed_xml;

    #[test]
    fn expands_self_closing_settings_root_cleanly() {
        let self_closing = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let updated = ensure_track_revisions(self_closing).unwrap().unwrap();
        verify_well_formed_xml(&updated).unwrap();
        assert_eq!(
            updated,
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/></w:settings>"#
        );
        assert!(ensure_track_revisions(&updated).unwrap().is_none());

        let with_space = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" />"#;
        let updated2 = ensure_update_fields(with_space).unwrap().unwrap();
        verify_well_formed_xml(&updated2).unwrap();
        assert_eq!(
            updated2,
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#
        );
        let updated3 = ensure_track_revisions(&updated2).unwrap().unwrap();
        verify_well_formed_xml(&updated3).unwrap();
        assert!(updated3.contains("<w:trackRevisions/>"));
        assert!(updated3.contains(r#"<w:updateFields w:val="true"/>"#));
    }

    #[test]
    fn inserts_track_revisions_and_update_fields_in_ct_settings_sequence_order() {
        let base = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:zoom w:percent="100"/><w:defaultTabStop w:val="420"/><w:compat/></w:settings>"#;
        let with_uf = ensure_update_fields(base).unwrap().unwrap();
        let with_both = ensure_track_revisions(&with_uf).unwrap().unwrap();
        verify_well_formed_xml(&with_both).unwrap();
        let i_zoom = with_both.find("<w:zoom").unwrap();
        let i_tr = with_both.find("<w:trackRevisions/>").unwrap();
        let i_tab = with_both.find("<w:defaultTabStop").unwrap();
        let i_eo = ensure_even_and_odd_headers(&with_both).unwrap().unwrap();
        verify_well_formed_xml(&i_eo).unwrap();
        let pos_tr = i_eo.find("<w:trackRevisions/>").unwrap();
        let pos_tab = i_eo.find("<w:defaultTabStop").unwrap();
        let pos_eo = i_eo.find("<w:evenAndOddHeaders/>").unwrap();
        let pos_uf = i_eo.find(r#"<w:updateFields w:val="true"/>"#).unwrap();
        let pos_compat = i_eo.find("<w:compat/>").unwrap();
        assert!(i_zoom < i_tr && i_tr < i_tab);
        assert!(
            pos_tr < pos_tab && pos_tab < pos_eo && pos_eo < pos_uf && pos_uf < pos_compat,
            "{i_eo}"
        );
        assert!(ensure_even_and_odd_headers(&i_eo).unwrap().is_none());
    }

    #[test]
    fn remove_update_fields_strips_self_closing_and_paired_ignoring_comments() {
        let clean = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="true"/> --><w:zoom w:percent="100"/></w:settings>"#;
        assert!(remove_update_fields(clean).unwrap().is_none());

        let self_closing = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="true"/> --><w:updateFields w:val="true"/><w:zoom w:percent="100"/></w:settings>"#;
        let out1 = remove_update_fields(self_closing).unwrap().unwrap();
        verify_well_formed_xml(&out1).unwrap();
        assert_eq!(out1, clean);
        assert!(remove_update_fields(&out1).unwrap().is_none());

        let paired = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="1"/> --><w:updateFields w:val="1"></w:updateFields><w:zoom w:percent="100"/></w:settings>"#;
        let out2 = remove_update_fields(paired).unwrap().unwrap();
        verify_well_formed_xml(&out2).unwrap();
        assert_eq!(
            out2,
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="1"/> --><w:zoom w:percent="100"/></w:settings>"#
        );
        assert!(remove_update_fields(&out2).unwrap().is_none());
    }

    #[test]
    fn strip_dirty_field_attrs_strips_truthy_only_and_preserves_comments_text_and_false() {
        let clean = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="false"/></w:r><w:r><w:t>w:dirty="true"</w:t></w:r></w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#;
        assert!(strip_dirty_field_attrs(clean).unwrap().is_none());

        let dirty = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r>"#,
            r#"<w:r><w:fldChar w:dirty='1' w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:fldChar w:dirty="false" w:fldCharType="end"/></w:r>"#,
            r#"<w:fldSimple w:instr="a > b" w:dirty="true"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple>"#,
            r#"<w:fldSimple w:dirty="1"/>"#,
            r#"</w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#,
        );
        let stripped = strip_dirty_field_attrs(dirty).unwrap().unwrap();
        verify_well_formed_xml(&stripped).unwrap();
        assert_eq!(
            stripped,
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:fldChar w:dirty="false" w:fldCharType="end"/></w:r>"#,
                r#"<w:fldSimple w:instr="a > b"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple>"#,
                r#"<w:fldSimple/>"#,
                r#"</w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#,
            )
        );
        assert!(strip_dirty_field_attrs(&stripped).unwrap().is_none());
    }

    #[test]
    fn issue_307_parses_and_upgrades_compatibility_mode_in_all_layouts() {
        let legacy_11 = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/></w:compat></w:settings>"#;
        assert_eq!(parse_compatibility_mode(legacy_11), Some(11));

        let (up_11, prev_11, ch_11) =
            upgrade_compatibility_mode_in_settings(Some(legacy_11), 15).unwrap();
        verify_well_formed_xml(&up_11).unwrap();
        assert_eq!(prev_11, Some(11));
        assert!(ch_11);
        assert_eq!(parse_compatibility_mode(&up_11), Some(15));

        // Idempotent when already 15
        let (up_idem, prev_idem, ch_idem) =
            upgrade_compatibility_mode_in_settings(Some(&up_11), 15).unwrap();
        assert_eq!(prev_idem, Some(15));
        assert!(!ch_idem);
        assert_eq!(up_idem, up_11);

        // Missing w:uri on existing compatSetting gets populated while updating val=12 -> 15
        let no_uri_12 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:val="12"/></w:compat></w:settings>"#;
        assert_eq!(parse_compatibility_mode(no_uri_12), Some(12));
        let (up_12, prev_12, ch_12) =
            upgrade_compatibility_mode_in_settings(Some(no_uri_12), 15).unwrap();
        verify_well_formed_xml(&up_12).unwrap();
        assert_eq!(prev_12, Some(12));
        assert!(ch_12);
        assert!(up_12.contains(r#"w:uri="http://schemas.microsoft.com/office/word""#));
        assert_eq!(parse_compatibility_mode(&up_12), Some(15));

        // Self-closing <w:compat/>
        let empty_compat = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat/></w:settings>"#;
        assert_eq!(parse_compatibility_mode(empty_compat), None);
        let (up_ec, prev_ec, ch_ec) =
            upgrade_compatibility_mode_in_settings(Some(empty_compat), 15).unwrap();
        verify_well_formed_xml(&up_ec).unwrap();
        assert_eq!(prev_ec, None);
        assert!(ch_ec);
        assert_eq!(parse_compatibility_mode(&up_ec), Some(15));

        // Existing <w:compat> with legacy flags preserves order
        let existing_compat = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:useSingleBorderforContiguousCells/></w:compat></w:settings>"#;
        let (up_c, _, ch_c) =
            upgrade_compatibility_mode_in_settings(Some(existing_compat), 15).unwrap();
        verify_well_formed_xml(&up_c).unwrap();
        assert!(ch_c);
        assert!(
            up_c.find("<w:useSingleBorderforContiguousCells/>").unwrap()
                < up_c.find("<w:compatSetting ").unwrap()
        );

        // Missing <w:compat> inserted in CT_Settings order (after endnotePr, before rsids/mathPr)
        let no_compat = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="420"/><w:rsids/><w:mathPr/></w:settings>"#;
        let (up_nc, _, ch_nc) =
            upgrade_compatibility_mode_in_settings(Some(no_compat), 15).unwrap();
        verify_well_formed_xml(&up_nc).unwrap();
        assert!(ch_nc);
        let p_tab = up_nc.find("<w:defaultTabStop").unwrap();
        let p_compat = up_nc.find("<w:compat>").unwrap();
        let p_rsids = up_nc.find("<w:rsids/>").unwrap();
        assert!(p_tab < p_compat && p_compat < p_rsids);
        assert_eq!(parse_compatibility_mode(&up_nc), Some(15));

        // Self-closing <w:settings/>
        let empty_settings = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let (up_es, _, ch_es) =
            upgrade_compatibility_mode_in_settings(Some(empty_settings), 15).unwrap();
        verify_well_formed_xml(&up_es).unwrap();
        assert!(ch_es);
        assert_eq!(parse_compatibility_mode(&up_es), Some(15));

        // Missing settings.xml (None) creates minimal valid word/settings.xml
        let (created, prev_none, ch_none) =
            upgrade_compatibility_mode_in_settings(None, 15).unwrap();
        verify_well_formed_xml(&created).unwrap();
        assert_eq!(prev_none, None);
        assert!(ch_none);
        assert_eq!(parse_compatibility_mode(&created), Some(15));
    }
}
