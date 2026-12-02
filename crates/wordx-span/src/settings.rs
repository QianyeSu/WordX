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
            Event::End(ref e) if e.name().as_ref() == "w:updateFields" => {
                if uf_depth > 0 {
                    uf_depth -= 1;
                    if uf_depth == 0 {
                        patches.delete(ByteSpan {
                            start: uf_start,
                            end: ev_end,
                        });
                    }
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
}
