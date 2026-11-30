use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, DocumentIndex, SpanError};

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

        let mut buf = original.to_string();
        // Apply strictly in descending order.
        for op in sorted.into_iter().rev() {
            buf.replace_range(op.span.start..op.span.end, &op.replacement);
        }

        verify_well_formed_xml(&buf)?;

        if let Some(expected_root) = orig_root {
            let new_root = extract_root_open_tag(&buf);
            if new_root.as_deref() != Some(expected_root) {
                return Err(SpanError::RootTagMutated);
            }
            let new_idx = DocumentIndex::parse(&buf)?;
            if !new_idx.ignorable_ok {
                return Err(SpanError::IgnorableNamespacesMissing(
                    new_idx.missing_ignorable_prefixes.join(", "),
                ));
            }
        }

        Ok(buf)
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
