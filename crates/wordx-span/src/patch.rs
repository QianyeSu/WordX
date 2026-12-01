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
                    if let Some(prefix) = key.strip_prefix(b"xmlns:") {
                        namespaces.push(
                            std::str::from_utf8(prefix)
                                .map(str::to_owned)
                                .unwrap_or_else(|_| String::from_utf8_lossy(prefix).into_owned()),
                        );
                    } else if key == b"xmlns" {
                        namespaces.push(String::new());
                    } else if key == b"mc:Ignorable" {
                        ignorable_raw = Some(
                            std::str::from_utf8(&attr.value)
                                .map(str::to_owned)
                                .unwrap_or_else(|_| {
                                    String::from_utf8_lossy(&attr.value).into_owned()
                                }),
                        );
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

/// Checks XML well-formedness via `quick-xml` without altering bytes.
pub fn verify_well_formed_xml(xml: &str) -> Result<(), SpanError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) => break,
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
                    b"w:document"
                        | b"w:hdr"
                        | b"w:ftr"
                        | b"w:footnotes"
                        | b"w:endnotes"
                        | b"w:comments"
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
}
