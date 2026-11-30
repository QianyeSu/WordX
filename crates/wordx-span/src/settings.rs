use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{PatchSet, SpanError};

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
    let mut insert_offset = None;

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
                insert_offset = Some(ev_end);
                break;
            }
            _ => {}
        }
    }

    let Some(offset) = insert_offset else {
        return Err(SpanError::XmlParse {
            offset: 0,
            detail: "missing <w:settings> root element in word/settings.xml".to_string(),
        });
    };

    let mut patches = PatchSet::new();
    patches.insert_at(offset, element_xml);
    let updated = patches.apply(settings_xml)?;
    Ok(Some(updated))
}
