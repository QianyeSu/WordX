use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, PatchSet, SpanError};

/// Surgically ensures `<w:trackRevisions/>` is present inside `word/settings.xml`.
/// Returns `Ok(None)` if already enabled, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_track_revisions(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(settings_xml, "<w:trackRevisions", "<w:trackRevisions/>")
}

/// Surgically ensures `<w:updateFields w:val="true"/>` is present inside `word/settings.xml`.
/// Returns `Ok(None)` if already present, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_update_fields(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(
        settings_xml,
        "<w:updateFields",
        r#"<w:updateFields w:val="true"/>"#,
    )
}

fn ensure_setting_element(
    settings_xml: &str,
    marker: &str,
    element_xml: &str,
) -> Result<Option<String>, SpanError> {
    if settings_xml.contains(marker) {
        return Ok(None);
    }

    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut patch: Option<(ByteSpan, String)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == b"w:settings" => {
                patch = Some((
                    ByteSpan {
                        start: ev_end,
                        end: ev_end,
                    },
                    element_xml.to_string(),
                ));
                break;
            }
            Event::Empty(ref e) if e.name().as_ref() == b"w:settings" => {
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
}
