use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, PatchSet, SpanError};

const POST_TRACK_REVISIONS: &[&[u8]] = &[
    b"doNotTrackMoves",
    b"doNotTrackFormatting",
    b"documentProtection",
    b"autoFormatOverride",
    b"styleLockTheme",
    b"styleLockQFSet",
    b"defaultTabStop",
    b"autoHyphenation",
    b"consecutiveHyphenLimit",
    b"hyphenationZone",
    b"doNotHyphenateCaps",
    b"showEnvelope",
    b"summaryLength",
    b"clickAndTypeStyle",
    b"defaultTableStyle",
    b"evenAndOddHeaders",
    b"bookFoldRevPrinting",
    b"bookFoldPrinting",
    b"bookFoldPrintingSheets",
    b"drawingGridHorizontalSpacing",
    b"drawingGridVerticalSpacing",
    b"displayHorizontalDrawingGridEvery",
    b"displayVerticalDrawingGridEvery",
    b"doNotUseMarginsForDrawingGridOrigin",
    b"drawingGridHorizontalOrigin",
    b"drawingGridVerticalOrigin",
    b"doNotShadeFormData",
    b"noPunctuationKerning",
    b"characterSpacingControl",
    b"printTwoOnOne",
    b"strictFirstAndLastChars",
    b"noLineBreaksAfter",
    b"noLineBreaksBefore",
    b"savePreviewPicture",
    b"doNotValidateAgainstSchema",
    b"saveInvalidXml",
    b"ignoreMixedContent",
    b"alwaysShowPlaceholderText",
    b"doNotDemarcateInvalidXml",
    b"saveXmlDataOnly",
    b"useXSLTWhenSaving",
    b"saveThroughXslt",
    b"showXMLTags",
    b"alwaysMergeEmptyNamespace",
    b"updateFields",
    b"hdrShapeDefaults",
    b"footnotePr",
    b"endnotePr",
    b"compat",
    b"docVars",
    b"rsids",
    b"mathPr",
    b"uiCompat97To2003",
    b"attachedSchema",
    b"themeFontLang",
    b"clrSchemeMapping",
    b"doNotIncludeSubdocsInStats",
    b"doNotAutoCompressPictures",
    b"compatSetting",
    b"decimalSymbol",
    b"listSeparator",
    b"docId",
    b"chartTrackingRefBased",
];

const POST_EVEN_AND_ODD_HEADERS: &[&[u8]] = &[
    b"bookFoldRevPrinting",
    b"bookFoldPrinting",
    b"bookFoldPrintingSheets",
    b"drawingGridHorizontalSpacing",
    b"drawingGridVerticalSpacing",
    b"displayHorizontalDrawingGridEvery",
    b"displayVerticalDrawingGridEvery",
    b"doNotUseMarginsForDrawingGridOrigin",
    b"drawingGridHorizontalOrigin",
    b"drawingGridVerticalOrigin",
    b"doNotShadeFormData",
    b"noPunctuationKerning",
    b"characterSpacingControl",
    b"printTwoOnOne",
    b"strictFirstAndLastChars",
    b"noLineBreaksAfter",
    b"noLineBreaksBefore",
    b"savePreviewPicture",
    b"doNotValidateAgainstSchema",
    b"saveInvalidXml",
    b"ignoreMixedContent",
    b"alwaysShowPlaceholderText",
    b"doNotDemarcateInvalidXml",
    b"saveXmlDataOnly",
    b"useXSLTWhenSaving",
    b"saveThroughXslt",
    b"showXMLTags",
    b"alwaysMergeEmptyNamespace",
    b"updateFields",
    b"hdrShapeDefaults",
    b"footnotePr",
    b"endnotePr",
    b"compat",
    b"docVars",
    b"rsids",
    b"mathPr",
    b"uiCompat97To2003",
    b"attachedSchema",
    b"themeFontLang",
    b"clrSchemeMapping",
    b"doNotIncludeSubdocsInStats",
    b"doNotAutoCompressPictures",
    b"compatSetting",
    b"decimalSymbol",
    b"listSeparator",
    b"docId",
    b"chartTrackingRefBased",
];

const POST_UPDATE_FIELDS: &[&[u8]] = &[
    b"hdrShapeDefaults",
    b"footnotePr",
    b"endnotePr",
    b"compat",
    b"docVars",
    b"rsids",
    b"mathPr",
    b"uiCompat97To2003",
    b"attachedSchema",
    b"themeFontLang",
    b"clrSchemeMapping",
    b"doNotIncludeSubdocsInStats",
    b"doNotAutoCompressPictures",
    b"compatSetting",
    b"decimalSymbol",
    b"listSeparator",
    b"docId",
    b"chartTrackingRefBased",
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
    post_elements: &[&[u8]],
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
                if !in_settings && e.name().as_ref() == b"w:settings" {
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
                if !in_settings && e.name().as_ref() == b"w:settings" {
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
                if depth == 0 && e.name().as_ref() == b"w:settings" {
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
}
