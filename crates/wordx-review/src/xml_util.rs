//! Crate-private XML attribute, `CT_OnOff`, and QName helpers shared across `wordx-review`.

use std::borrow::Cow;

use quick_xml::events::BytesStart;
use quick_xml::events::attributes::Attribute;

/// Decodes an XML attribute value using XML 1.0 normalization and entity unescaping,
/// falling back to the raw attribute text on malformed entity or decode errors.
#[inline]
pub(crate) fn decode_attr_lossy(attr: &Attribute<'_>) -> String {
    wordx_span::decode_attr_value(attr)
        .map(Cow::into_owned)
        .unwrap_or_else(|_| attr.value.to_string())
}

/// Finds the first attribute matching `key` on `e` and decodes its value lossily
/// (falling back to raw attribute text on decode errors).
#[inline]
pub(crate) fn attr_value_lossy(e: &BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(decode_attr_lossy(&attr));
        }
    }
    None
}

/// Finds an attribute matching `key` on `e` and decodes its value strictly
/// using XML 1.0 rules, returning `None` if absent or if decoding fails.
#[inline]
pub(crate) fn attr_value_strict(e: &BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            if let Ok(v) = wordx_span::decode_attr_value(&attr) {
                return Some(v.into_owned());
            }
        }
    }
    None
}

/// Parses an OOXML `CT_OnOff` element's `w:val` attribute using strict decoding.
/// Absent or undecodable `w:val` evaluates to `true`; `"0"`, `"false"`, and `"off"`
/// (case-insensitive, trimmed) evaluate to `false`.
#[inline]
pub(crate) fn parse_on_off_strict(e: &BytesStart<'_>) -> bool {
    match attr_value_strict(e, "w:val") {
        None => true,
        Some(v) => !crate::is_bytes_disabled_on_off(v.as_bytes()),
    }
}

/// Parses an OOXML `CT_OnOff` element's raw `w:val` attribute without entity unescaping.
/// Absent `w:val` evaluates to `true`; `"0"`, `"false"`, and `"off"`
/// (case-insensitive, ASCII-trimmed) evaluate to `false`.
#[inline]
pub(crate) fn parse_on_off_raw(e: &BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val" {
            return !crate::is_bytes_disabled_on_off(attr.value.as_ref().as_bytes());
        }
    }
    true
}

/// Returns the local name portion of an XML QName (after the last `:`),
/// or the entire string if no prefix separator is present.
#[inline]
pub(crate) fn xml_local_name(raw: &str) -> &str {
    match raw.rfind(':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quick_xml::Reader;
    use quick_xml::events::Event;

    fn parse_empty_tag(xml: &str) -> BytesStart<'static> {
        let mut reader = Reader::from_str(xml);
        match reader.read_event().unwrap() {
            Event::Empty(e) | Event::Start(e) => e.into_owned(),
            other => panic!("expected start/empty tag, got {other:?}"),
        }
    }

    #[test]
    fn decode_attr_lossy_and_attr_value_lossy_fall_back_on_malformed_entity() {
        let tag = parse_empty_tag(r#"<w:t a="alpha &amp; beta" b="raw &bogus; text"/>"#);
        let attrs: Vec<_> = tag.attributes().flatten().collect();
        assert_eq!(decode_attr_lossy(&attrs[0]), "alpha & beta");
        assert_eq!(decode_attr_lossy(&attrs[1]), "raw &bogus; text");

        assert_eq!(attr_value_lossy(&tag, "a").as_deref(), Some("alpha & beta"));
        assert_eq!(
            attr_value_lossy(&tag, "b").as_deref(),
            Some("raw &bogus; text")
        );
        assert_eq!(attr_value_lossy(&tag, "missing"), None);
    }

    #[test]
    fn attr_value_strict_returns_none_on_malformed_entity() {
        let tag = parse_empty_tag(r#"<w:t a="alpha &amp; beta" b="raw &bogus; text"/>"#);
        assert_eq!(
            attr_value_strict(&tag, "a").as_deref(),
            Some("alpha & beta")
        );
        assert_eq!(attr_value_strict(&tag, "b"), None);
        assert_eq!(attr_value_strict(&tag, "missing"), None);
    }

    #[test]
    fn parse_on_off_strict_and_raw_handle_ooxml_values() {
        // Absent w:val -> enabled
        let bare = parse_empty_tag(r#"<w:b/>"#);
        assert!(parse_on_off_strict(&bare));
        assert!(parse_on_off_raw(&bare));

        // Disabled values (case-insensitive, whitespace-trimmed)
        for val in ["0", "false", "FALSE", "off", "Off", "  0  ", " false "] {
            let xml = format!(r#"<w:b w:val="{val}"/>"#);
            let tag = parse_empty_tag(&xml);
            assert!(
                !parse_on_off_strict(&tag),
                "strict expected false for {val:?}"
            );
            assert!(!parse_on_off_raw(&tag), "raw expected false for {val:?}");
        }

        // Enabled values
        for val in ["1", "true", "TRUE", "on", "ON"] {
            let xml = format!(r#"<w:b w:val="{val}"/>"#);
            let tag = parse_empty_tag(&xml);
            assert!(
                parse_on_off_strict(&tag),
                "strict expected true for {val:?}"
            );
            assert!(parse_on_off_raw(&tag), "raw expected true for {val:?}");
        }

        // Numeric character entity for '0' (&#48;): strict decodes to "0" -> false;
        // raw inspects unescaped "&#48;" -> true.
        let escaped_zero = parse_empty_tag(r#"<w:b w:val="&#48;"/>"#);
        assert!(!parse_on_off_strict(&escaped_zero));
        assert!(parse_on_off_raw(&escaped_zero));

        // Malformed entity: strict returns None -> true; raw sees "&bogus;" -> true.
        let malformed = parse_empty_tag(r#"<w:b w:val="&bogus;"/>"#);
        assert!(parse_on_off_strict(&malformed));
        assert!(parse_on_off_raw(&malformed));
    }

    #[test]
    fn xml_local_name_strips_qname_prefixes() {
        assert_eq!(xml_local_name("w:p"), "p");
        assert_eq!(xml_local_name("c:chart"), "chart");
        assert_eq!(xml_local_name("chart"), "chart");
        assert_eq!(xml_local_name("a:b:val"), "val");
        assert_eq!(xml_local_name("ns:"), "");
        assert_eq!(xml_local_name(""), "");
    }
}
