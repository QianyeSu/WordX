use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, SpanError};

/// A single byte-span mutation to splice onto the original XML string.
#[derive(Debug, Clone)]
pub struct PatchOp {
    pub span: ByteSpan,
    pub replacement: String,
}

/// Accumulates non-overlapping byte-span patches and applies them in strictly
/// descending offset order so earlier indices never drift.
#[derive(Debug, Default, Clone)]
pub struct PatchSet {
    ops: Vec<PatchOp>,
}

impl PatchSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Replaces `[span.start..span.end]` with `replacement`.
    pub fn replace(&mut self, span: ByteSpan, replacement: impl Into<String>) {
        self.ops.push(PatchOp {
            span,
            replacement: replacement.into(),
        });
    }

    /// Inserts `xml` at byte offset `offset`.
    pub fn insert_at(&mut self, offset: usize, xml: impl Into<String>) {
        self.ops.push(PatchOp {
            span: ByteSpan {
                start: offset,
                end: offset,
            },
            replacement: xml.into(),
        });
    }

    /// Deletes `[span.start..span.end]`.
    pub fn delete(&mut self, span: ByteSpan) {
        self.ops.push(PatchOp {
            span,
            replacement: String::new(),
        });
    }

    /// Validates patch bounds, checks for overlaps, applies in descending order,
    /// and verifies both XML well-formedness and byte-identical root open tag.
    pub fn apply(&self, original: &str) -> Result<String, SpanError> {
        for op in &self.ops {
            if op.span.start > op.span.end
                || op.span.end > original.len()
                || !original.is_char_boundary(op.span.start)
                || !original.is_char_boundary(op.span.end)
            {
                return Err(SpanError::InvalidSpan {
                    start: op.span.start,
                    end: op.span.end,
                    len: original.len(),
                });
            }
        }

        let mut sorted = self.ops.clone();
        // Sort ascending first to detect overlaps cleanly.
        sorted.sort_by_key(|op| (op.span.start, op.span.end));
        for pair in sorted.windows(2) {
            let a = pair[0].span;
            let b = pair[1].span;
            // Two inserts at the exact same offset are ambiguous; reject overlap.
            let overlaps = if a.is_empty() && b.is_empty() {
                a.start == b.start
            } else {
                a.end > b.start
            };
            if overlaps {
                return Err(SpanError::OverlappingPatches {
                    a_start: a.start,
                    a_end: a.end,
                    b_start: b.start,
                    b_end: b.end,
                });
            }
        }

        let orig_root = extract_root_open_tag(original);

        // Single-pass O(N + sum(replacements)) forward splice instead of O(K*L) memmoves.
        let mut total_delta: isize = 0;
        for op in &sorted {
            total_delta += op.replacement.len() as isize - (op.span.end - op.span.start) as isize;
        }
        let cap = (original.len() as isize + total_delta).max(0) as usize;
        let mut buf = String::with_capacity(cap);
        let mut cursor = 0usize;
        for op in sorted {
            buf.push_str(&original[cursor..op.span.start]);
            buf.push_str(&op.replacement);
            cursor = op.span.end;
        }
        buf.push_str(&original[cursor..]);

        verify_well_formed_xml(&buf)?;

        if let Some(expected_root) = orig_root {
            let new_root = extract_root_open_tag(&buf);
            if new_root.as_deref() != Some(expected_root) {
                return Err(SpanError::RootTagMutated);
            }
            check_root_ignorable(expected_root)?;
        }

        Ok(buf)
    }
}

/// O(1) validation of `mc:Ignorable` prefixes against declared `xmlns:*` attributes
/// on the root opening tag without re-parsing the entire document.
fn check_root_ignorable(root_open_tag: &str) -> Result<(), SpanError> {
    let mut reader = Reader::from_str(root_open_tag);
    reader.config_mut().trim_text(false);
    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let mut namespaces: Vec<String> = Vec::new();
                let mut ignorable_raw: Option<String> = None;
                for attr in e.attributes().flatten() {
                    let key = attr.key.as_ref();
                    if let Some(prefix) = key.strip_prefix("xmlns:") {
                        namespaces.push(prefix.to_string());
                    } else if key == "xmlns" {
                        namespaces.push(String::new());
                    } else if key == "mc:Ignorable" {
                        ignorable_raw = Some(attr.value.to_string());
                    }
                }
                if let Some(raw) = ignorable_raw {
                    let missing: Vec<String> = raw
                        .split_whitespace()
                        .filter(|p| !namespaces.iter().any(|ns| ns == p))
                        .map(str::to_string)
                        .collect();
                    if !missing.is_empty() {
                        return Err(SpanError::IgnorableNamespacesMissing(missing.join(", ")));
                    }
                }
                return Ok(());
            }
            Ok(Event::Eof) => return Ok(()),
            Err(e) => {
                return Err(SpanError::XmlParse {
                    offset: pos,
                    detail: e.to_string(),
                });
            }
            Ok(_) => {}
        }
    }
}

fn validate_element_attributes(
    e: &quick_xml::events::BytesStart<'_>,
    pos: usize,
) -> Result<(), SpanError> {
    for attr_res in e.attributes() {
        let attr = attr_res.map_err(|err| SpanError::XmlParse {
            offset: pos,
            detail: err.to_string(),
        })?;
        let decoded = crate::decode_attr_value(&attr).map_err(|err| SpanError::XmlParse {
            offset: pos,
            detail: err.to_string(),
        })?;
        if let Some(bad) = decoded.chars().find(|&c| !crate::is_valid_xml_1_0_char(c)) {
            return Err(SpanError::XmlParse {
                offset: pos,
                detail: format!(
                    "illegal XML 1.0 character U+{:04X} in attribute value",
                    bad as u32
                ),
            });
        }
    }
    Ok(())
}

/// Checks XML well-formedness via `quick-xml` without altering bytes.
pub fn verify_well_formed_xml(xml: &str) -> Result<(), SpanError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut open_depth = 0usize;
    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                open_depth += 1;
                validate_element_attributes(e, pos)?;
            }
            Ok(Event::Empty(ref e)) => {
                validate_element_attributes(e, pos)?;
            }
            Ok(Event::End(_)) => {
                open_depth = open_depth
                    .checked_sub(1)
                    .ok_or_else(|| SpanError::XmlParse {
                        offset: pos,
                        detail: "unexpected closing tag".to_string(),
                    })?;
            }
            Ok(Event::Text(ref e)) => {
                let text = e.xml10_content();
                if text.contains("]]>") {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "illegal `]]>` sequence in XML text".to_string(),
                    });
                }
                if let Some(bad) = text.chars().find(|&c| !crate::is_valid_xml_1_0_char(c)) {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!("illegal XML 1.0 character U+{:04X} in text", bad as u32),
                    });
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                crate::decode_general_ref(e).map_err(|err| SpanError::XmlParse {
                    offset: pos,
                    detail: err.to_string(),
                })?;
            }
            Ok(Event::Eof) => {
                if open_depth != 0 {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!("unclosed XML element(s) at EOF (depth={open_depth})"),
                    });
                }
                break;
            }
            Ok(_) => {}
            Err(e) => {
                return Err(SpanError::XmlParse {
                    offset: pos,
                    detail: e.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn extract_root_open_tag(xml: &str) -> Option<&str> {
    let mut reader = Reader::from_str(xml);
    loop {
        let start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e))
                if matches!(
                    e.name().as_ref(),
                    "w:document" | "w:hdr" | "w:ftr" | "w:footnotes" | "w:endnotes" | "w:comments"
                ) =>
            {
                let end = reader.buffer_position() as usize;
                return Some(&xml[start..end]);
            }
            Ok(Event::Eof) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pass_handles_hundreds_of_mixed_patches_and_checks_ignorable() {
        let mut body = String::from(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>"#,
        );
        let mut patches = PatchSet::new();
        for i in 0..500usize {
            let p_start = body.len();
            let item = format!(r#"<w:p><w:r><w:t>item_{i:03}</w:t></w:r></w:p>"#);
            body.push_str(&item);
            let tok = format!("item_{i:03}");
            let rel = item.find(&tok).unwrap();
            let span = ByteSpan {
                start: p_start + rel,
                end: p_start + rel + tok.len(),
            };
            if i % 3 == 0 {
                patches.replace(span, format!("NEW_{i:03}"));
            } else if i % 3 == 1 {
                patches.delete(span);
            } else {
                patches.insert_at(span.end, "_TAIL");
            }
        }
        body.push_str("</w:body></w:document>");

        let out = patches.apply(&body).unwrap();
        assert!(out.contains("NEW_000"));
        assert!(!out.contains("item_001"));
        assert!(out.contains("item_002_TAIL"));
        assert!(out.contains("NEW_498"));

        // Invalid mc:Ignorable prefix must still be caught in O(1) without full re-parse.
        let bad_doc = r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" mc:Ignorable="w14 w99"><w:body><w:p><w:r><w:t>a</w:t></w:r></w:p></w:body></w:document>"#;
        let pos = bad_doc.find(">a<").unwrap() + 1;
        let mut bad_patch = PatchSet::new();
        bad_patch.replace(
            ByteSpan {
                start: pos,
                end: pos + 1,
            },
            "b",
        );
        let err = bad_patch.apply(bad_doc).unwrap_err();
        assert!(
            matches!(err, SpanError::IgnorableNamespacesMissing(ref m) if m.contains("w14") && m.contains("w99"))
        );
    }

    #[test]
    fn verify_well_formed_xml_rejects_malformed_and_illegal_xml10_constructs() {
        let invalid_cases = [
            // Truncated / unclosed element at EOF
            r#"<w:p><w:r><w:t>hello</w:t></w:r>"#,
            // Stray closing tag
            r#"<w:p></w:p></w:p>"#,
            // Duplicate attributes on Start and Empty
            r#"<w:p w:val="1" w:val="2"><w:r/></w:p>"#,
            r#"<w:pStyle w:val="1" w:val="2"/>"#,
            // Unquoted attribute
            r#"<w:pStyle w:val=Heading1/>"#,
            // Undeclared named entities in text and attributes
            r#"<w:t>&nbsp;</w:t>"#,
            r#"<w:t>&unknown;</w:t>"#,
            r#"<w:p w:val="&nbsp;"/>"#,
            // Illegal XML 1.0 character references in text and attributes
            r#"<w:t>&#0;</w:t>"#,
            r#"<w:t>&#x0B;</w:t>"#,
            r#"<w:t>&#xFFFE;</w:t>"#,
            r#"<w:p w:val="&#0;"/>"#,
            r#"<w:p w:val="&#x0B;"/>"#,
            // Illegal CDEnd outside CDATA
            r#"<w:t>bad ]]> sequence</w:t>"#,
            // Raw illegal XML 1.0 control chars & noncharacters
            "<w:t>raw\x00null</w:t>",
            "<w:t>raw\x0Bvt</w:t>",
            "<w:t>nonchar\u{FFFE}</w:t>",
            "<w:t>nonchar\u{FFFF}</w:t>",
            "<w:p w:val=\"raw\x00attr\"/>",
            "<w:p w:val=\"raw\x0Battr\"/>",
        ];

        for case in invalid_cases {
            let err = verify_well_formed_xml(case).unwrap_err();
            assert!(
                matches!(err, SpanError::XmlParse { .. }),
                "expected XmlParse error for {case:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn verify_well_formed_xml_accepts_empty_multi_element_fragments_and_valid_xml10() {
        verify_well_formed_xml("").unwrap();
        verify_well_formed_xml(
            "<w:r><w:t>Alpha &amp; &#x2013; &#160;</w:t></w:r><w:r><w:t>Beta\t\n\r</w:t></w:r>",
        )
        .unwrap();
        verify_well_formed_xml(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>&lt;ok&gt; &quot;quoted&quot; &apos;s&apos;</w:t></w:r></w:p></w:body></w:document>"#,
        )
        .unwrap();

        let fragment = r#"<w:r><w:t>One</w:t></w:r><w:r><w:t>Two</w:t></w:r>"#;
        let pos = fragment.find("Two").unwrap();
        let mut patches = PatchSet::new();
        patches.replace(
            ByteSpan {
                start: pos,
                end: pos + 3,
            },
            "Three",
        );
        let patched = patches.apply(fragment).unwrap();
        assert_eq!(
            patched,
            r#"<w:r><w:t>One</w:t></w:r><w:r><w:t>Three</w:t></w:r>"#
        );

        assert!(crate::is_valid_xml_1_0_char('\t'));
        assert!(crate::is_valid_xml_1_0_char('\n'));
        assert!(crate::is_valid_xml_1_0_char('\r'));
        assert!(!crate::is_valid_xml_1_0_char('\0'));
        assert!(!crate::is_valid_xml_1_0_char('\x0B'));
        assert!(!crate::is_valid_xml_1_0_char('\u{FFFE}'));
        assert!(!crate::is_valid_xml_1_0_char('\u{FFFF}'));
    }
}
