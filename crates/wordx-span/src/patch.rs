use std::collections::HashMap;
use std::collections::hash_map::Entry;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, SpanError};

/// OOXML Office Math Markup Language (OMML) namespace URI.
pub const OMML_NS_URI: &str = "http://schemas.openxmlformats.org/officeDocument/2006/math";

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

    pub fn ops(&self) -> &[PatchOp] {
        &self.ops
    }

    /// Appends all queued [`PatchOp`] entries from `other` into `self`.
    pub fn extend(&mut self, other: PatchSet) {
        self.ops.extend(other.ops);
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
            if new_root.map(normalize_root_open_tag) != Some(normalize_root_open_tag(expected_root))
            {
                return Err(SpanError::RootTagMutated);
            }
            check_root_ignorable(expected_root)?;
        }

        Ok(buf)
    }
}

/// Finds the UTF-8 byte offset where new body-end `<w:p>` elements should be inserted
/// in `word/document.xml` (immediately before the direct `<w:body>`-child trailing
/// `<w:sectPr>` if present, otherwise immediately before `</w:body>`).
///
/// Ignores `<w:sectPr>` elements nested inside `<w:pPr>`, `<w:sectPrChange>`, or
/// `<mc:Fallback>`, as well as XML comments and text content. Returns `Ok(None)` when
/// no non-empty `<w:body>...</w:body>` element exists.
pub fn find_body_end_insert_offset(doc_xml: &str) -> Result<Option<usize>, SpanError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut body_depth: Option<usize> = None;
    let mut fallback_depth = 0usize;
    let mut trailing_sect_pr: Option<usize> = None;
    let mut body_end_offset: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if let Some(depth) = body_depth.as_mut() {
                    *depth += 1;
                    if qname == "mc:Fallback" {
                        fallback_depth += 1;
                    } else if *depth == 1 && fallback_depth == 0 {
                        if qname == "w:sectPr" {
                            trailing_sect_pr = Some(ev_start);
                        } else if matches!(qname, "w:p" | "w:tbl" | "w:sdt") {
                            trailing_sect_pr = None;
                        }
                    }
                } else if qname == "w:body" {
                    body_depth = Some(0);
                }
            }
            Event::Empty(ref e) => {
                if let Some(depth) = body_depth {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if depth == 0 && fallback_depth == 0 {
                        if qname == "w:sectPr" {
                            trailing_sect_pr = Some(ev_start);
                        } else if matches!(qname, "w:p" | "w:tbl" | "w:sdt") {
                            trailing_sect_pr = None;
                        }
                    }
                }
            }
            Event::End(ref e) => {
                if let Some(depth) = body_depth.as_mut() {
                    if *depth == 0 {
                        body_end_offset = Some(ev_start);
                        break;
                    }
                    if e.name().as_ref() == "mc:Fallback" && fallback_depth > 0 {
                        fallback_depth -= 1;
                    }
                    *depth -= 1;
                }
            }
            _ => {}
        }
    }

    Ok(body_end_offset.map(|end| trailing_sect_pr.unwrap_or(end)))
}

/// O(1) validation of `mc:Ignorable` prefixes against declared `xmlns:*` attributes
/// on the root opening tag without re-parsing the entire document.
fn check_root_ignorable(root_open_tag: &str) -> Result<(), SpanError> {
    let mut reader = Reader::from_str(root_open_tag);
    reader.config_mut().trim_text(false);
    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let mut namespaces: Vec<String> = Vec::new();
                let mut ignorable_raw: Option<String> = None;
                for attr_res in e.attributes() {
                    let attr = attr_res.map_err(|err| SpanError::XmlParse {
                        offset: pos,
                        detail: err.to_string(),
                    })?;
                    let key = attr.key.as_ref();
                    if let Some(prefix) = key.strip_prefix("xmlns:") {
                        let decoded =
                            crate::decode_attr_value(&attr).map_err(|err| SpanError::XmlParse {
                                offset: pos,
                                detail: err.to_string(),
                            })?;
                        if !decoded.trim().is_empty() {
                            namespaces.push(prefix.to_string());
                        }
                    } else if key == "xmlns" {
                        namespaces.push(String::new());
                    } else if key == "mc:Ignorable" {
                        let decoded =
                            crate::decode_attr_value(&attr).map_err(|err| SpanError::XmlParse {
                                offset: pos,
                                detail: err.to_string(),
                            })?;
                        ignorable_raw = Some(decoded.into_owned());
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
/// Remains fragment-compatible (accepts headless multi-element fragments such as `<w:r/>`).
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

/// Ensures the root element opening (or empty) tag of an XML part declares `attr_name="uri"`.
///
/// Uses XML attribute parsing (not raw substring matching) on the first root element so
/// attributes such as `data-xmlns:m="..."` do not trigger false positives. Preserves all
/// existing root attributes and `mc:Ignorable` verbatim via byte insertion before `>` / `/>`.
pub fn ensure_part_xmlns(xml: &str, attr_name: &str, uri: &str) -> Result<String, SpanError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return Ok(xml.to_string()),
            Event::Start(ref e) | Event::Empty(ref e) => {
                for attr_res in e.attributes() {
                    let attr = attr_res.map_err(|err| SpanError::XmlParse {
                        offset: ev_start,
                        detail: err.to_string(),
                    })?;
                    if attr.key.as_ref() == attr_name {
                        return Ok(xml.to_string());
                    }
                }
                let tag = &xml[ev_start..ev_end];
                let insert_at = if tag.ends_with("/>") {
                    ev_end - 2
                } else if tag.ends_with('>') {
                    ev_end - 1
                } else {
                    return Err(SpanError::XmlParse {
                        offset: ev_start,
                        detail: "malformed root opening tag terminator".to_string(),
                    });
                };
                let ins = format!(r#" {attr_name}="{}""#, crate::escape_xml_attr(uri));
                let mut out = String::with_capacity(xml.len() + ins.len());
                out.push_str(&xml[..insert_at]);
                out.push_str(&ins);
                out.push_str(&xml[insert_at..]);
                verify_well_formed_xml(&out)?;
                return Ok(out);
            }
            _ => {}
        }
    }
}

/// Incremental XML well-formedness and lexical namespace-scope checker.
///
/// Tracks `xmlns:*` declarations lexically across `Event::Start` / `Event::End` (and transiently
/// for `Event::Empty`), pre-seeding only XML 1.0 built-ins (`xml`, `xmlns`). Rejects empty
/// documents, mismatched/unclosed tags, illegal `xmlns:prefix=""`, and any prefixed element or
/// attribute whose prefix is not bound in the current lexical scope.
#[derive(Debug, Clone)]
pub struct XmlWellFormedChecker {
    open_tag_buf: String,
    open_tag_starts: Vec<usize>,
    ns_counts: HashMap<Box<str>, u32>,
    ns_undo_entries: Vec<Box<str>>,
    ns_undo_frames: Vec<(usize, usize)>,
    pending_attr_buf: String,
    pending_attr_spans: Vec<(usize, usize)>,
    saw_root: bool,
    saw_decl: bool,
    saw_misc_or_ws: bool,
}

impl Default for XmlWellFormedChecker {
    fn default() -> Self {
        Self::new()
    }
}

impl XmlWellFormedChecker {
    /// Creates a new checker pre-seeded with XML 1.0 built-in namespace prefixes (`xml`, `xmlns`).
    pub fn new() -> Self {
        let mut ns_counts = HashMap::with_capacity(8);
        ns_counts.insert(Box::from("xml"), 1);
        ns_counts.insert(Box::from("xmlns"), 1);
        Self {
            open_tag_buf: String::new(),
            open_tag_starts: Vec::new(),
            ns_counts,
            ns_undo_entries: Vec::new(),
            ns_undo_frames: Vec::new(),
            pending_attr_buf: String::new(),
            pending_attr_spans: Vec::new(),
            saw_root: false,
            saw_decl: false,
            saw_misc_or_ws: false,
        }
    }

    fn bind_ns(&mut self, prefix: &str) {
        if let Some(count) = self.ns_counts.get_mut(prefix) {
            *count = count.saturating_add(1);
            self.ns_undo_entries.push(prefix.into());
        } else {
            let boxed: Box<str> = prefix.into();
            self.ns_counts.insert(boxed.clone(), 1);
            self.ns_undo_entries.push(boxed);
        }
    }

    fn rollback_ns(&mut self, undo_start: usize) {
        for prefix in self.ns_undo_entries.drain(undo_start..) {
            if let Entry::Occupied(mut entry) = self.ns_counts.entry(prefix) {
                let count = entry.get_mut();
                if *count <= 1 {
                    entry.remove();
                } else {
                    *count -= 1;
                }
            }
        }
    }

    fn validate_tag_single_pass(
        &mut self,
        e: &quick_xml::events::BytesStart<'_>,
        pos: usize,
    ) -> Result<usize, SpanError> {
        let undo_start = self.ns_undo_entries.len();
        if let Err(err) = self.validate_tag_single_pass_inner(e, pos) {
            if self.ns_undo_entries.len() > undo_start {
                self.rollback_ns(undo_start);
            }
            self.pending_attr_buf.clear();
            self.pending_attr_spans.clear();
            return Err(err);
        }
        Ok(undo_start)
    }

    fn validate_tag_single_pass_inner(
        &mut self,
        e: &quick_xml::events::BytesStart<'_>,
        pos: usize,
    ) -> Result<(), SpanError> {
        self.pending_attr_buf.clear();
        self.pending_attr_spans.clear();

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
            let key = attr.key.as_ref();
            if key == "xmlns" {
                continue;
            }
            if let Some(prefix) = key.strip_prefix("xmlns:") {
                if prefix.is_empty() {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "empty prefix in `xmlns:` namespace declaration".to_string(),
                    });
                }
                if decoded.trim().is_empty() {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!(
                            "illegal empty namespace declaration `{key}=\"\"` in XML 1.0"
                        ),
                    });
                }
                self.bind_ns(prefix);
            } else if let Some((prefix, _local)) = key.split_once(':')
                && (prefix.is_empty() || !self.ns_counts.contains_key(prefix))
            {
                let start = self.pending_attr_buf.len();
                self.pending_attr_buf.push_str(key);
                let end = self.pending_attr_buf.len();
                self.pending_attr_spans.push((start, end));
            }
        }

        let elem_qname = e.name();
        let elem_qname_str = elem_qname.as_ref();
        if let Some((prefix, _local)) = elem_qname_str.split_once(':')
            && (prefix.is_empty() || prefix == "xmlns" || !self.ns_counts.contains_key(prefix))
        {
            return Err(SpanError::XmlParse {
                offset: pos,
                detail: format!(
                    "unbound namespace prefix '{prefix}' on element <{elem_qname_str}>"
                ),
            });
        }

        for &(start, end) in &self.pending_attr_spans {
            let attr_qname = &self.pending_attr_buf[start..end];
            if let Some((prefix, _local)) = attr_qname.split_once(':')
                && (prefix.is_empty() || !self.ns_counts.contains_key(prefix))
            {
                return Err(SpanError::XmlParse {
                    offset: pos,
                    detail: format!(
                        "unbound namespace prefix '{prefix}' on attribute '{attr_qname}' on <{elem_qname_str}>"
                    ),
                });
            }
        }

        Ok(())
    }

    /// Validates a single `quick_xml::events::Event` at byte offset `pos` in `xml`.
    pub fn check_event(
        &mut self,
        xml: &str,
        pos: usize,
        event: &Event<'_>,
    ) -> Result<(), SpanError> {
        match event {
            Event::Decl(_) => {
                let at_start = pos == 0 || (pos == 3 && xml.starts_with('\u{FEFF}'));
                if !at_start || self.saw_decl || self.saw_root || self.saw_misc_or_ws {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "unexpected XML declaration `<?xml ...?>` outside document start"
                            .to_string(),
                    });
                }
                self.saw_decl = true;
            }
            Event::PI(e) => {
                self.saw_misc_or_ws = true;
                let target = e
                    .as_ref()
                    .split(|c: char| c.is_ascii_whitespace())
                    .next()
                    .unwrap_or("");
                if target.eq_ignore_ascii_case("xml") {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "illegal `<?xml ...?>` processing instruction".to_string(),
                    });
                }
            }
            Event::Comment(_) => {
                self.saw_misc_or_ws = true;
            }
            Event::DocType(_) => {
                if self.saw_root {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "unexpected DOCTYPE after root element".to_string(),
                    });
                }
                self.saw_misc_or_ws = true;
            }
            Event::Start(e) => {
                if self.saw_root && self.open_tag_starts.is_empty() {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!("unexpected second root element <{}>", e.name().as_ref()),
                    });
                }
                self.saw_root = true;
                let undo_start = self.validate_tag_single_pass(e, pos)?;
                let tag_start = self.open_tag_buf.len();
                self.open_tag_buf.push_str(e.name().as_ref());
                self.open_tag_starts.push(tag_start);
                if self.ns_undo_entries.len() > undo_start {
                    self.ns_undo_frames
                        .push((self.open_tag_starts.len(), undo_start));
                }
            }
            Event::Empty(e) => {
                if self.saw_root && self.open_tag_starts.is_empty() {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!("unexpected second root element <{}/>", e.name().as_ref()),
                    });
                }
                self.saw_root = true;
                let undo_start = self.validate_tag_single_pass(e, pos)?;
                if self.ns_undo_entries.len() > undo_start {
                    self.rollback_ns(undo_start);
                }
            }
            Event::End(e) => {
                let qname = e.name();
                let got = qname.as_ref();
                let closing_depth = self.open_tag_starts.len();
                if let Some(tag_start) = self.open_tag_starts.pop() {
                    let expected = &self.open_tag_buf[tag_start..];
                    if expected == got {
                        self.open_tag_buf.truncate(tag_start);
                        if let Some(&(frame_depth, undo_start)) = self.ns_undo_frames.last()
                            && frame_depth == closing_depth
                        {
                            self.ns_undo_frames.pop();
                            self.rollback_ns(undo_start);
                        }
                    } else {
                        let detail =
                            format!("mismatched closing tag </{got}> (expected </{expected}>)");
                        self.open_tag_buf.truncate(tag_start);
                        return Err(SpanError::XmlParse {
                            offset: pos,
                            detail,
                        });
                    }
                } else {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!("unexpected closing tag </{got}>"),
                    });
                }
            }
            Event::Text(e) => {
                self.saw_misc_or_ws = true;
                let text = e.xml10_content();
                if self.open_tag_starts.is_empty() && !text.bytes().all(|b| b.is_ascii_whitespace())
                {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "unexpected top-level text outside root element".to_string(),
                    });
                }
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
            Event::CData(e) => {
                if self.open_tag_starts.is_empty() {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: "unexpected top-level CDATA section outside root element"
                            .to_string(),
                    });
                }
                if let Some(bad) = e
                    .as_ref()
                    .chars()
                    .find(|&c| !crate::is_valid_xml_1_0_char(c))
                {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail: format!("illegal XML 1.0 character U+{:04X} in CDATA", bad as u32),
                    });
                }
            }
            Event::GeneralRef(e) => {
                if self.open_tag_starts.is_empty() {
                    return Err(SpanError::XmlParse {
                        offset: pos,
                        detail:
                            "unexpected top-level entity/character reference outside root element"
                                .to_string(),
                    });
                }
                crate::decode_general_ref(e).map_err(|err| SpanError::XmlParse {
                    offset: pos,
                    detail: err.to_string(),
                })?;
            }
            Event::Eof => {}
        }
        Ok(())
    }

    /// Validates end-of-document invariants (non-empty root and no unclosed tags).
    pub fn finish(&self, pos: usize) -> Result<(), SpanError> {
        if !self.saw_root {
            return Err(SpanError::XmlParse {
                offset: pos,
                detail: "empty XML document".to_string(),
            });
        }
        if !self.open_tag_starts.is_empty() {
            let mut joined = String::with_capacity(
                self.open_tag_buf.len() + self.open_tag_starts.len().saturating_sub(1) * 2,
            );
            for (idx, &start) in self.open_tag_starts.iter().enumerate() {
                if idx > 0 {
                    joined.push_str(", ");
                }
                let end = self
                    .open_tag_starts
                    .get(idx + 1)
                    .copied()
                    .unwrap_or(self.open_tag_buf.len());
                joined.push_str(&self.open_tag_buf[start..end]);
            }
            return Err(SpanError::XmlParse {
                offset: pos,
                detail: format!("unclosed XML tag(s): {joined}"),
            });
        }
        Ok(())
    }
}

/// Validates full-part XML well-formedness AND generic lexical namespace scoping.
///
/// Tracks `xmlns:*` declarations lexically across `Event::Start` / `Event::End` (and transiently
/// for `Event::Empty`), pre-seeding only XML 1.0 built-ins (`xml`, `xmlns`). Rejects empty
/// documents, mismatched/unclosed tags, illegal `xmlns:prefix=""`, and any prefixed element or
/// attribute whose prefix is not bound in the current lexical scope.
pub fn verify_well_formed_part_xml(xml: &str) -> Result<(), SpanError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut checker = XmlWellFormedChecker::new();
    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) => {
                checker.finish(pos)?;
                break;
            }
            Ok(ref event) => {
                checker.check_event(xml, pos, event)?;
            }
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

fn normalize_root_open_tag(tag: &str) -> &str {
    tag.strip_suffix("/>")
        .or_else(|| tag.strip_suffix('>'))
        .unwrap_or(tag)
        .trim_end()
}

fn extract_root_open_tag(xml: &str) -> Option<&str> {
    let mut reader = Reader::from_str(xml);
    loop {
        let start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if matches!(
                    e.local_name().as_ref(),
                    "document"
                        | "hdr"
                        | "ftr"
                        | "footnotes"
                        | "endnotes"
                        | "comments"
                        | "settings"
                        | "styles"
                        | "numbering"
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

    #[test]
    fn ensure_part_xmlns_checks_exact_attribute_boundaries_and_preserves_ignorable() {
        let base = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
            r#"xmlns:data-xmlns="urn:decoy" data-xmlns:m="decoy" data-note="xmlns:m=" mc:Ignorable="w14"><w:body/></w:document>"#,
        );
        let updated = ensure_part_xmlns(base, "xmlns:m", OMML_NS_URI).unwrap();
        assert!(updated.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)));
        assert!(updated.contains(r#"data-xmlns:m="decoy""#));
        assert!(updated.contains(r#"data-note="xmlns:m=""#));
        assert!(updated.contains(r#"mc:Ignorable="w14""#));
        verify_well_formed_part_xml(&updated).unwrap();

        // Calling again is a byte-identical no-op.
        assert_eq!(
            ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI).unwrap(),
            updated
        );

        // Self-closing root element inserts before `/>`.
        let empty_root =
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let empty_updated = ensure_part_xmlns(empty_root, "xmlns:m", OMML_NS_URI).unwrap();
        assert!(empty_updated.ends_with(&format!(r#" xmlns:m="{OMML_NS_URI}"/>"#)));
        verify_well_formed_part_xml(&empty_updated).unwrap();
    }

    #[test]
    fn verify_well_formed_part_xml_enforces_lexical_namespace_scope() {
        // Valid part with built-in xml:space, same-tag out-of-order attr xmlns, and nested scope.
        let valid = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p w14:paraId="11111111" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
            r#"<w:r><w:t xml:space="preserve"> hi </w:t></w:r>"#,
            r#"<p:custom xmlns:p="urn:example:p"><p:empty p:attr="1"/></p:custom>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        verify_well_formed_part_xml(valid).unwrap();

        // Unbound element prefix <m:oMath>
        let unbound_math = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><m:oMath/></w:p></w:body></w:document>"#;
        let err = verify_well_formed_part_xml(unbound_math).unwrap_err();
        assert!(
            err.to_string().contains("unbound namespace prefix 'm'"),
            "{err}"
        );

        // Unbound element prefix <wp:docPr>
        let unbound_wp = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:drawing><wp:docPr id="1" name="A"/></w:drawing></w:r></w:p></w:body></w:document>"#;
        let err = verify_well_formed_part_xml(unbound_wp).unwrap_err();
        assert!(
            err.to_string().contains("unbound namespace prefix 'wp'"),
            "{err}"
        );

        // Unbound attribute prefix w14:paraId
        let unbound_attr = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p w14:paraId="11111111"/></w:body></w:document>"#;
        let err = verify_well_formed_part_xml(unbound_attr).unwrap_err();
        assert!(
            err.to_string().contains("unbound namespace prefix 'w14'"),
            "{err}"
        );

        // Scope popped after child exits (including Event::Empty scope)
        let leaked_scope = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><p:ok xmlns:p="urn:example:p"/></w:p>"#,
            r#"<w:p><p:escaped/></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let err = verify_well_formed_part_xml(leaked_scope).unwrap_err();
        assert!(
            err.to_string().contains("unbound namespace prefix 'p'"),
            "{err}"
        );

        // Illegal empty xmlns:x=""
        let empty_xmlns = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:x=""><w:body/></w:document>"#;
        let err = verify_well_formed_part_xml(empty_xmlns).unwrap_err();
        assert!(
            err.to_string()
                .contains("illegal empty namespace declaration"),
            "{err}"
        );

        // Mismatched tag & empty doc rejected by part validator
        assert!(verify_well_formed_part_xml("").is_err());
        assert!(verify_well_formed_part_xml(r#"<w:p xmlns:w="urn:w"><w:r></w:p>"#).is_err());

        // Fragment-compatible verify_well_formed_xml continues accepting headless <w:r>
        verify_well_formed_xml("<w:r><w:t>headless</w:t></w:r>").unwrap();
    }

    #[test]
    fn find_body_end_insert_offset_ignores_nested_sectpr_and_fallback() {
        // 1. Trailing <w:sectPr> containing <w:sectPrChange><w:sectPr> returns outer <w:sectPr>
        let with_change = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/><w:sectPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let off1 = find_body_end_insert_offset(with_change).unwrap().unwrap();
        assert!(with_change[off1..].starts_with(r#"<w:sectPr><w:pgSz w:w="11906""#));

        // 2. No trailing body <w:sectPr>, earlier <w:pPr><w:sectPr> falls back to </w:body>
        let inline_only = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Sec 2</w:t></w:r></w:p>"#,
            r#"<!-- <w:sectPr/> -->"#,
            r#"</w:body></w:document>"#,
        );
        let off2 = find_body_end_insert_offset(inline_only).unwrap().unwrap();
        assert!(inline_only[off2..].starts_with("</w:body>"));

        // 3. <mc:Fallback><w:sectPr/> is ignored; falls back to </w:body>
        let with_fallback = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:p><w:r><w:t>C</w:t></w:r></w:p></mc:Choice><mc:Fallback><w:sectPr/></mc:Fallback></mc:AlternateContent>"#,
            r#"</w:body></w:document>"#,
        );
        let off3 = find_body_end_insert_offset(with_fallback).unwrap().unwrap();
        assert!(with_fallback[off3..].starts_with("</w:body>"));

        // 4. Empty <w:body/> returns None
        let empty_body = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>"#;
        assert_eq!(find_body_end_insert_offset(empty_body).unwrap(), None);
    }

    #[test]
    fn patch_protects_self_closing_settings_styles_numbering_ignorable_and_part_xml() {
        // 1. Self-closing roots protect mc:Ignorable and allow clean expansion without false RootTagMutated.
        let empty_settings = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let close_pos = empty_settings.rfind("/>").unwrap();
        let mut expand_patch = PatchSet::new();
        expand_patch.replace(
            ByteSpan {
                start: close_pos,
                end: empty_settings.len(),
            },
            "><w:trackRevisions/></w:settings>",
        );
        let expanded = expand_patch.apply(empty_settings).unwrap();
        assert_eq!(
            expanded,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/></w:settings>"#
        );

        let bad_empty_hdr = r#"<w:hdr xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" mc:Ignorable="w99"/>"#;
        let empty_patch = PatchSet::new();
        let err = empty_patch.apply(bad_empty_hdr).unwrap_err();
        assert!(matches!(err, SpanError::IgnorableNamespacesMissing(ref m) if m == "w99"));

        // 2. Decode entities in mc:Ignorable.
        let ent_doc = r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" mc:Ignorable="w14&#x20;w15"><w:body><w:p><w:r><w:t>a</w:t></w:r></w:p></w:body></w:document>"#;
        let pos = ent_doc.find(">a<").unwrap() + 1;
        let mut p = PatchSet::new();
        p.replace(
            ByteSpan {
                start: pos,
                end: pos + 1,
            },
            "b",
        );
        assert!(p.apply(ent_doc).is_ok());

        // 3. Protect <w:settings>, <w:styles>, <w:numbering> roots and mc:Ignorable.
        for root_tag in ["w:settings", "w:styles", "w:numbering"] {
            let xml = format!(
                r#"<{root_tag} xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:child/></{root_tag}>"#
            );
            let mut mutate_root = PatchSet::new();
            let gt = xml.find('>').unwrap();
            mutate_root.insert_at(gt, r#" extra="1""#);
            let err = mutate_root.apply(&xml).unwrap_err();
            assert!(
                matches!(err, SpanError::RootTagMutated),
                "expected RootTagMutated for {root_tag}, got {err:?}"
            );

            let bad_ign = format!(
                r#"<{root_tag} xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" mc:Ignorable="w14"><w:child/></{root_tag}>"#
            );
            let err2 = PatchSet::new().apply(&bad_ign).unwrap_err();
            assert!(
                matches!(err2, SpanError::IgnorableNamespacesMissing(ref m) if m == "w14"),
                "expected IgnorableNamespacesMissing for {root_tag}, got {err2:?}"
            );
        }

        // 4. verify_well_formed_part_xml rejects mid-doc <?xml?>, top-level CDATA, and top-level GeneralRef.
        let mid_decl = r#"<?xml version="1.0"?><w:document xmlns:w="urn:w"><?xml version="1.0"?><w:body/></w:document>"#;
        assert!(matches!(
            verify_well_formed_part_xml(mid_decl).unwrap_err(),
            SpanError::XmlParse { .. }
        ));

        let top_cdata_before =
            r#"<![CDATA[bad]]><w:document xmlns:w="urn:w"><w:body/></w:document>"#;
        assert!(matches!(
            verify_well_formed_part_xml(top_cdata_before).unwrap_err(),
            SpanError::XmlParse { .. }
        ));

        let top_cdata_after =
            r#"<w:document xmlns:w="urn:w"><w:body/></w:document><![CDATA[bad]]>"#;
        assert!(matches!(
            verify_well_formed_part_xml(top_cdata_after).unwrap_err(),
            SpanError::XmlParse { .. }
        ));

        let top_ref_before = r#"&amp;<w:document xmlns:w="urn:w"><w:body/></w:document>"#;
        assert!(matches!(
            verify_well_formed_part_xml(top_ref_before).unwrap_err(),
            SpanError::XmlParse { .. }
        ));

        let top_ref_after = r#"<w:document xmlns:w="urn:w"><w:body/></w:document>&#x20;"#;
        assert!(matches!(
            verify_well_formed_part_xml(top_ref_after).unwrap_err(),
            SpanError::XmlParse { .. }
        ));

        // 5. verify_well_formed_part_xml accepts leading UTF-8 BOM with or without <?xml?> decl.
        let bom_with_decl =
            "\u{FEFF}<?xml version=\"1.0\"?><w:document xmlns:w=\"urn:w\"><w:body/></w:document>";
        verify_well_formed_part_xml(bom_with_decl).unwrap();
        let bom_no_decl = "\u{FEFF}<w:document xmlns:w=\"urn:w\"><w:body/></w:document>";
        verify_well_formed_part_xml(bom_no_decl).unwrap();
    }

    fn build_synthetic_ooxml_document(paragraph_count: usize) -> String {
        let mut xml = String::with_capacity(paragraph_count * 72 + 2048);
        xml.push_str(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#);
        xml.push_str(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#,
        );
        for i in 0..34usize {
            xml.push_str(&format!(r#" xmlns:ns{i}="urn:example:ns:{i}""#));
        }
        xml.push_str("><w:body>");
        for i in 0..paragraph_count {
            xml.push_str(&format!(
                r#"<w:p><w:r><w:t xml:space="preserve">Paragraph {i} sample text</w:t></w:r></w:p>"#
            ));
        }
        xml.push_str("</w:body></w:document>");
        xml
    }

    #[test]
    #[ignore = "release performance benchmark for verify_well_formed_part_xml"]
    fn bench_verify_well_formed_part_xml_200k_tags() {
        let xml = build_synthetic_ooxml_document(50_000);
        // Warm up once before timing.
        verify_well_formed_part_xml(&xml).unwrap();

        let mut durations = Vec::with_capacity(10);
        for _ in 0..10 {
            let start = std::time::Instant::now();
            verify_well_formed_part_xml(&xml).unwrap();
            durations.push(start.elapsed());
        }
        durations.sort();
        let median = durations[durations.len() / 2];
        println!(
            "verify_well_formed_part_xml 50k paragraphs ({} bytes): median={:.2} ms (min={:.2} ms, max={:.2} ms)",
            xml.len(),
            median.as_secs_f64() * 1000.0,
            durations[0].as_secs_f64() * 1000.0,
            durations[durations.len() - 1].as_secs_f64() * 1000.0,
        );
    }

    #[test]
    fn xml_checker_nested_prefix_shadowing_preserves_outer_binding() {
        let shadowed = concat!(
            r#"<w:document xmlns:w="urn:outer">"#,
            r#"<w:body>"#,
            r#"<w:p xmlns:w="urn:inner" xmlns:xml="http://www.w3.org/XML/1998/namespace">"#,
            r#"<w:r><w:t xml:space="preserve">inner</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">outer still bound</w:t></w:r></w:p>"#,
            r#"</w:body>"#,
            r#"</w:document>"#,
        );
        verify_well_formed_part_xml(shadowed).unwrap();
    }

    #[test]
    fn xml_checker_out_of_order_xmlns_and_error_precedence() {
        // Out-of-order xmlns:* declared after prefixed attributes on both Start and Empty tags.
        let out_of_order = concat!(
            r#"<w:document xmlns:w="urn:w"><w:body>"#,
            r#"<w:p a:k1="1" a:k2="2" xmlns:a="urn:a">"#,
            r#"<b:item b:v="3" xmlns:b="urn:b"/>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        verify_well_formed_part_xml(out_of_order).unwrap();

        // Invalid XML 1.0 character in a later attribute takes precedence over an earlier unbound prefix.
        let bad_char_and_unbound =
            "<w:document xmlns:w=\"urn:w\"><w:p bad:attr=\"1\" ok=\"raw\x00null\"/></w:document>";
        let err = verify_well_formed_part_xml(bad_char_and_unbound).unwrap_err();
        assert!(
            err.to_string().contains("illegal XML 1.0 character U+0000"),
            "expected illegal XML 1.0 char error precedence, got: {err}"
        );

        // Unbound element prefix takes precedence over unbound attribute prefix on the same tag.
        let unbound_elem_and_attr =
            r#"<w:document xmlns:w="urn:w"><bad:elem other:attr="1"/></w:document>"#;
        let err = verify_well_formed_part_xml(unbound_elem_and_attr).unwrap_err();
        assert!(
            err.to_string()
                .contains("unbound namespace prefix 'bad' on element <bad:elem>"),
            "expected element prefix precedence, got: {err}"
        );
    }

    #[test]
    fn xml_checker_empty_rollback_safety_and_finish_unclosed_tags() {
        let mut checker = XmlWellFormedChecker::new();

        // Drive an Event::Start for root, then a valid Event::Empty with local xmlns:p,
        // then an invalid Event::Empty with local xmlns:q that fails on an unbound element prefix.
        let snippet = concat!(
            r#"<w:document xmlns:w="urn:w">"#,
            r#"<p:ok xmlns:p="urn:p" p:v="1"/>"#,
            r#"<missing:tag xmlns:q="urn:q"/>"#,
            r#"<w:body><w:p>"#,
        );
        let mut reader = Reader::from_str(snippet);
        reader.config_mut().trim_text(false);

        // 1. <w:document xmlns:w="urn:w">
        let pos = reader.buffer_position() as usize;
        let ev = reader.read_event().unwrap();
        checker.check_event(snippet, pos, &ev).unwrap();
        assert!(checker.ns_counts.contains_key("w"));

        // 2. <p:ok xmlns:p="urn:p" p:v="1"/> -> Ok, transient 'p' rolled back immediately.
        let pos = reader.buffer_position() as usize;
        let ev = reader.read_event().unwrap();
        checker.check_event(snippet, pos, &ev).unwrap();
        assert!(!checker.ns_counts.contains_key("p"));
        assert_eq!(checker.ns_undo_entries.len(), 1);

        // 3. <missing:tag xmlns:q="urn:q"/> -> Err, transient 'q' must NOT leak.
        let pos = reader.buffer_position() as usize;
        let ev = reader.read_event().unwrap();
        let err = checker.check_event(snippet, pos, &ev).unwrap_err();
        assert!(
            err.to_string()
                .contains("unbound namespace prefix 'missing'")
        );
        assert!(!checker.ns_counts.contains_key("q"));
        assert_eq!(checker.ns_undo_entries.len(), 1);

        // 4. Open <w:body> and <w:p>, then verify finish() reconstructs exact unclosed tag names.
        for _ in 0..2 {
            let pos = reader.buffer_position() as usize;
            let ev = reader.read_event().unwrap();
            checker.check_event(snippet, pos, &ev).unwrap();
        }
        let finish_err = checker.finish(snippet.len()).unwrap_err();
        assert!(
            finish_err
                .to_string()
                .contains("unclosed XML tag(s): w:document, w:body, w:p"),
            "unexpected finish error: {finish_err}"
        );
    }

    #[test]
    fn xml_checker_open_tag_buf_capacity_bounded_by_depth() {
        let xml = build_synthetic_ooxml_document(2_000);
        let mut reader = Reader::from_str(&xml);
        reader.config_mut().trim_text(false);
        let mut checker = XmlWellFormedChecker::new();
        let mut seen_paragraphs = 0usize;
        let mut steady_capacity = 0usize;

        loop {
            let pos = reader.buffer_position() as usize;
            match reader.read_event().unwrap() {
                Event::Eof => {
                    checker.finish(pos).unwrap();
                    break;
                }
                ref ev => {
                    checker.check_event(&xml, pos, ev).unwrap();
                    assert!(
                        checker.ns_undo_frames.len() <= 1,
                        "only root declares xmlns:*, got {} undo frames",
                        checker.ns_undo_frames.len()
                    );
                    if matches!(ev, Event::End(e) if e.name().as_ref() == "w:p") {
                        seen_paragraphs += 1;
                        if seen_paragraphs == 1 {
                            steady_capacity = checker.open_tag_buf.capacity();
                        } else {
                            assert_eq!(
                                checker.open_tag_buf.capacity(),
                                steady_capacity,
                                "open_tag_buf reallocated beyond steady-state depth capacity"
                            );
                        }
                    }
                }
            }
        }

        assert_eq!(seen_paragraphs, 2_000);
        assert!(checker.open_tag_buf.is_empty());
        assert!(checker.open_tag_starts.is_empty());
        assert!(checker.ns_undo_frames.is_empty());
        assert!(checker.ns_undo_entries.is_empty());
        assert_eq!(checker.ns_counts.len(), 2);
        assert!(checker.ns_counts.contains_key("xml"));
        assert!(checker.ns_counts.contains_key("xmlns"));
    }
}
