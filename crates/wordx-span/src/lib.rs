pub mod index;
pub mod patch;
pub mod protect;
pub mod runs;
pub mod segments;
pub mod settings;
pub mod streaming;
pub mod style;
pub mod table;

use thiserror::Error;

pub use index::{
    BookmarkSpan, ByteSpan, CommentRef, DocumentIndex, FieldSpan, MathSpan, OrphanFldChar,
    ParagraphSpan, RevisionStats, TableSpan, TextboxParagraphSpan, TextboxSpan,
};
pub use patch::{
    OMML_NS_URI, PatchOp, PatchSet, XmlWellFormedChecker, ensure_part_xmlns,
    find_body_end_insert_offset, verify_well_formed_part_xml, verify_well_formed_xml,
};
pub use protect::{
    AgilePasswordHash, CRYPT_ALG_SID_SHA384, CRYPT_ALG_SID_SHA512, DEFAULT_AGILE_SALT_LEN,
    DEFAULT_AGILE_SPIN_COUNT, DocumentProtectionHash, compute_agile_protection_hash,
    generate_agile_password_hash, verify_agile_password_hash,
};
pub use runs::{RunBuilder, escape_xml_attr, escape_xml_text, space_preserve_attr};
pub use segments::{
    BarrierKind, EditableCluster, EditableRun, InsWrapperInfo, ProtectedBarrier,
    extract_editable_clusters, extract_editable_clusters_with_context,
    extract_editable_clusters_with_opts, extract_protected_barriers_with_context,
    extract_protected_barriers_with_opts, scan_container_incoming_complex_fields,
};
pub use settings::{
    DocumentProtectionInfo, DocumentProtectionSpec, ProtectionMode, clear_document_protection,
    ensure_even_and_odd_headers, ensure_track_revisions, ensure_update_fields,
    parse_document_protection, parse_document_protection_with_hash, remove_update_fields,
    set_document_protection, strip_dirty_field_attrs,
};
pub use streaming::{
    DocumentStats, StreamedPara, StreamingSearchHit, scan_paragraphs_streaming,
    search_paragraphs_streaming,
};
pub use style::{
    ParaStyleTemplate, RunStyle, extract_para_style_template, inject_ppr_revision_marker,
};
pub use table::{TableCellSpan, TableRowSpan, parse_table_structure};

/// Returns `true` if `ch` is a valid XML 1.0 `Char` production.
pub fn is_valid_xml_1_0_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// Resolves an XML `Event::GeneralRef` (`&amp;`, `&#x2013;`, etc.) into decoded text.
pub fn decode_general_ref(
    e: &quick_xml::events::BytesRef<'_>,
) -> Result<std::borrow::Cow<'static, str>, quick_xml::errors::Error> {
    if let Some(ch) = e.resolve_char_ref()? {
        if !is_valid_xml_1_0_char(ch) {
            return Err(quick_xml::errors::Error::Escape(
                quick_xml::escape::EscapeError::UnrecognizedEntity(
                    0..e.len(),
                    format!("illegal XML 1.0 character reference: &#x{:X};", ch as u32),
                ),
            ));
        }
        return Ok(std::borrow::Cow::Owned(ch.to_string()));
    }
    if let Some(pre) = quick_xml::escape::resolve_predefined_entity(e.as_ref()) {
        return Ok(std::borrow::Cow::Borrowed(pre));
    }
    Err(quick_xml::errors::Error::Escape(
        quick_xml::escape::EscapeError::UnrecognizedEntity(0..e.len(), e.as_ref().to_string()),
    ))
}

/// Normalizes and unescapes an XML attribute value using XML 1.0 rules.
pub fn decode_attr_value<'a>(
    attr: &quick_xml::events::attributes::Attribute<'a>,
) -> Result<std::borrow::Cow<'a, str>, quick_xml::errors::Error> {
    attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
}

/// Normalizes and unescapes an XML attribute value using XML 1.0 rules,
/// falling back to the raw attribute text on decode error.
#[inline]
pub fn decode_attr_lossy(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    decode_attr_value(attr)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| attr.value.to_string())
}

/// Looks up an attribute by exact key name on a `BytesStart` tag, decoding it with
/// XML 1.0 rules and falling back to the raw attribute text on decode error.
pub fn attr_value_lossy(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(decode_attr_lossy(&attr));
        }
    }
    None
}

/// Looks up an attribute by exact key name on a `BytesStart` tag, decoding it with
/// XML 1.0 rules and returning `None` if decoding fails.
pub fn attr_value_strict(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key
            && let Ok(v) = decode_attr_value(&attr)
        {
            return Some(v.into_owned());
        }
    }
    None
}

#[inline]
fn is_on_off_disabled_value(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "0" || trimmed.eq_ignore_ascii_case("false") || trimmed.eq_ignore_ascii_case("off")
}

/// Parses an OOXML `CT_OnOff` element's `w:val` attribute using strict XML 1.0 decoding.
///
/// Missing `w:val` (or a value that fails XML decoding) is treated as `true`.
/// Trimmed case-insensitive `"0"`, `"false"`, or `"off"` is treated as `false`.
pub fn parse_on_off_strict(e: &quick_xml::events::BytesStart<'_>) -> bool {
    match attr_value_strict(e, "w:val") {
        None => true,
        Some(v) => !is_on_off_disabled_value(&v),
    }
}

/// Parses an OOXML `CT_OnOff` element's raw `w:val` attribute without XML entity decoding.
///
/// Missing `w:val` is treated as `true`.
/// Trimmed case-insensitive `"0"`, `"false"`, or `"off"` is treated as `false`.
pub fn parse_on_off_raw(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val" {
            return !is_on_off_disabled_value(attr.value.as_ref());
        }
    }
    true
}

/// Extracts the local name from an XML QName by returning the substring after the last `':'`.
#[inline]
pub fn xml_local_name(qname: &str) -> &str {
    match qname.rfind(':') {
        Some(pos) => &qname[pos + 1..],
        None => qname,
    }
}

/// Decodes raw text bytes (UTF-8, UTF-8 BOM, UTF-16LE BOM, or UTF-16BE BOM)
/// into a UTF-8 `String` without retaining leading BOM characters.
pub fn decode_text_bytes_to_string(bytes: &[u8]) -> Result<String, String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest)
            .map(str::to_string)
            .map_err(|e| format!("invalid UTF-8 after BOM: {e}"));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let is_le = bytes[0] == 0xFF;
        let payload = &bytes[2..];
        if !payload.len().is_multiple_of(2) {
            return Err(format!(
                "truncated UTF-16{} payload ({} odd byte(s) after BOM)",
                if is_le { "LE" } else { "BE" },
                payload.len()
            ));
        }
        let units = payload.as_chunks::<2>().0.iter().map(|&pair| {
            if is_le {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        });
        let mut out = String::with_capacity(payload.len() / 2);
        for decoded in char::decode_utf16(units) {
            match decoded {
                Ok(ch) => out.push(ch),
                Err(e) => {
                    return Err(format!(
                        "invalid UTF-16{} surrogate code unit 0x{:04X}",
                        if is_le { "LE" } else { "BE" },
                        e.unpaired_surrogate()
                    ));
                }
            }
        }
        return Ok(out);
    }
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|e| format!("invalid UTF-8: {e}"))
}

/// Reads a text file and decodes UTF-8, UTF-8 BOM, UTF-16LE BOM, or UTF-16BE BOM bytes.
pub fn read_text_file_bom_aware(path: &std::path::Path) -> Result<String, std::io::Error> {
    let bytes = std::fs::read(path)?;
    decode_text_bytes_to_string(&bytes)
        .map_err(|detail| std::io::Error::new(std::io::ErrorKind::InvalidData, detail))
}

#[derive(Debug, Error)]
pub enum SpanError {
    #[error("XML parse error at byte offset {offset}: {detail}")]
    XmlParse { offset: usize, detail: String },
    #[error("invalid byte span [{start}..{end}) for document length {len}")]
    InvalidSpan {
        start: usize,
        end: usize,
        len: usize,
    },
    #[error(
        "overlapping patch spans [{a_start}..{a_end}) and [{b_start}..{b_end}) are not allowed"
    )]
    OverlappingPatches {
        a_start: usize,
        a_end: usize,
        b_start: usize,
        b_end: usize,
    },
    #[error("root <w:document> opening tag was unexpectedly mutated")]
    RootTagMutated,
    #[error("mc:Ignorable references undeclared XML namespace prefixes: {0}")]
    IgnorableNamespacesMissing(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DOC: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" mc:Ignorable="w14 w15"><w:body><w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:t>Hello </w:t></w:r><w:ins w:id="10" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t>world</w:t></w:r></w:ins></w:p><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"a":1} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:body></w:document>"#;

    #[test]
    fn parses_namespaces_paragraphs_and_fields_accurately() {
        let idx = DocumentIndex::parse(SAMPLE_DOC).unwrap();
        assert!(idx.ignorable_ok);
        assert_eq!(idx.mc_ignorable, vec!["w14", "w15"]);
        assert_eq!(idx.paragraphs.len(), 2);
        assert_eq!(idx.paragraphs[0].style.as_deref(), Some("BodyText"));
        assert_eq!(idx.paragraphs[0].plain_text, "Hello world");
        assert_eq!(idx.paragraphs[0].original_text, "Hello ");
        assert_eq!(idx.paragraphs[0].final_text, "Hello world");
        assert_eq!(idx.revision_stats.ins_count, 1);
        assert_eq!(idx.revision_stats.max_id, 10);
        assert_eq!(idx.fields.len(), 1);
        assert!(idx.fields[0].balanced);
        assert_eq!(idx.fields[0].display_text, "1");
        assert!(idx.fields[0].instr_text.contains("ADDIN ZOTERO_ITEM"));
    }

    #[test]
    fn descending_patch_preserves_root_tag_and_untouched_bytes() {
        let idx = DocumentIndex::parse(SAMPLE_DOC).unwrap();
        let orig_root = idx.root_open_tag_span.slice(SAMPLE_DOC);
        let p0_orig = idx.paragraphs[0].span.slice(SAMPLE_DOC);

        let mut patches = PatchSet::new();
        let sep = idx.fields[0].separate_run_span.unwrap();
        let end = idx.fields[0].end_run_span.unwrap();
        patches.delete(ByteSpan {
            start: idx.fields[0].begin_run_span.start,
            end: sep.end,
        });
        patches.delete(end);

        let patched = patches.apply(SAMPLE_DOC).unwrap();
        let idx2 = DocumentIndex::parse(&patched).unwrap();
        assert_eq!(idx2.root_open_tag_span.slice(&patched), orig_root);
        assert_eq!(idx2.paragraphs[0].span.slice(&patched), p0_orig);
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[1].plain_text, "1");
    }

    #[test]
    fn rejects_overlapping_patches() {
        let mut patches = PatchSet::new();
        patches.delete(ByteSpan { start: 10, end: 20 });
        patches.delete(ByteSpan { start: 15, end: 25 });
        let err = patches.apply("012345678901234567890123456789").unwrap_err();
        assert!(matches!(err, SpanError::OverlappingPatches { .. }));
    }

    #[test]
    fn run_builder_attaches_space_preserve_and_isolates_superscript_minus() {
        let r = RunBuilder::new(" in ").bold(true).build_xml();
        assert!(r.contains(r#"xml:space="preserve""#));
        assert!(r.contains("<w:b/><w:bCs/>"));

        let sup = RunBuilder::new("−1").superscript(true).build_xml();
        assert!(!sup.contains("eastAsia"));
        assert!(sup.contains(r#"<w:vertAlign w:val="superscript"/>"#));
    }

    #[test]
    fn extracts_style_template_cleaning_ppr_revisions() {
        let p = r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:ins w:id="99" w:author="Old" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:color w:val="1F4E79"/><w:sz w:val="22"/></w:rPr><w:t>Hello</w:t></w:r></w:p>"#;
        let tpl = extract_para_style_template(p);
        assert!(!tpl.p_pr_xml.contains("<w:ins"));
        assert!(tpl.p_pr_xml.contains(r#"w:val="Normal""#));
        assert_eq!(tpl.run_style.font, "Arial");
        assert_eq!(tpl.run_style.size_half_pt, 22);
        assert_eq!(tpl.run_style.color.as_deref(), Some("1F4E79"));
    }

    #[test]
    fn parses_table_structure_with_nested_table_isolation() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl><w:tr><w:tc><w:tcPr><w:tcW w:w="2000"/></w:tcPr><w:p><w:r><w:t>A1</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Nested</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rows = parse_table_structure(doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells.len(), 2);
        assert_eq!(rows[0].cells[0].text, "A1");
        assert!(rows[0].cells[0].tc_pr_end.is_some());
        assert_eq!(rows[0].cells[1].text, "B1");
    }

    #[test]
    fn editable_clusters_keep_zotero_fields_as_hard_barriers() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t>Alpha </w:t></w:r><w:r><w:t>beta</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN ZOTERO_ITEM </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:ins w:id="5" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:r><w:t> gamma</w:t></w:r></w:ins>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let clusters = extract_editable_clusters(doc, idx.paragraphs[0].span).unwrap();
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].combined_text, "Alpha beta");
        assert_eq!(clusters[0].runs.len(), 2);
        assert!(clusters[0].ins_wrapper.is_none());
        assert_eq!(clusters[1].combined_text, " gamma");
        assert!(clusters[1].ins_wrapper.is_some());
    }

    #[test]
    fn ensures_track_revisions_in_settings() {
        let s = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:zoom w:percent="100"/></w:settings>"#;
        let out = ensure_track_revisions(s).unwrap().unwrap();
        assert!(out.contains("<w:trackRevisions/>"));
        assert!(ensure_track_revisions(&out).unwrap().is_none());
        let out2 = ensure_update_fields(&out).unwrap().unwrap();
        assert!(out2.contains(r#"<w:updateFields w:val="true"/>"#));
        assert!(ensure_update_fields(&out2).unwrap().is_none());
    }

    #[test]
    fn indexes_headers_textboxes_bookmarks_para_id_and_skips_mc_fallback() {
        let hdr = concat!(
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">"#,
            r#"<w:p w14:paraId="1A2B3C4D"><w:bookmarkStart w:id="0" w:name="HdrMark"/><w:r><w:t>Running Header</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:p><w:r><w:drawing><w:txbxContent><w:p><w:r><w:t>Box Text</w:t></w:r></w:p></w:txbxContent></w:drawing></w:r></w:p></mc:Choice><mc:Fallback><w:p><w:r><w:t>Fallback Duplicate</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent>"#,
            r#"</w:hdr>"#
        );
        let idx = DocumentIndex::parse(hdr).unwrap();
        assert!(idx.ignorable_ok);
        assert_eq!(idx.paragraphs.len(), 3);
        assert_eq!(idx.paragraphs[0].para_id.as_deref(), Some("1A2B3C4D"));
        assert!(idx.paragraphs[2].in_textbox);
        assert_eq!(idx.paragraphs[2].final_text, "Box Text");
        assert!(
            !hdr[..].is_empty()
                && idx
                    .paragraphs
                    .iter()
                    .all(|p| p.final_text != "Fallback Duplicate")
        );
        assert_eq!(idx.bookmarks.len(), 1);
        assert_eq!(idx.bookmarks[0].name, "HdrMark");

        let mut patches = PatchSet::new();
        patches.replace(
            idx.paragraphs[0].span,
            r#"<w:p w14:paraId="1A2B3C4D"><w:r><w:t>Updated Header</w:t></w:r></w:p>"#,
        );
        let updated = patches.apply(hdr).unwrap();
        assert!(updated.contains("Updated Header"));
    }

    #[test]
    fn tracks_orphan_and_duplicate_fld_chars() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.fields.len(), 2);
        assert!(idx.fields[0].balanced);
        assert!(!idx.fields[1].balanced);
        let kinds: Vec<&str> = idx
            .orphan_fld_chars
            .iter()
            .map(|o| o.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "stray_separate",
                "unmatched_end",
                "duplicate_separate",
                "unclosed_begin"
            ]
        );
    }

    #[test]
    fn decodes_utf8_and_utf16_boms_from_bytes_and_files() {
        let sample = "Hello 世界 — α\r\nLine 2";
        assert_eq!(
            decode_text_bytes_to_string(sample.as_bytes()).unwrap(),
            sample
        );

        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(sample.as_bytes());
        assert_eq!(decode_text_bytes_to_string(&utf8_bom).unwrap(), sample);

        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in sample.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text_bytes_to_string(&utf16_le).unwrap(), sample);

        let mut utf16_be = vec![0xFE, 0xFF];
        for unit in sample.encode_utf16() {
            utf16_be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_text_bytes_to_string(&utf16_be).unwrap(), sample);

        assert!(decode_text_bytes_to_string(&[0xFF, 0xFE, 0x41]).is_err());
        assert!(decode_text_bytes_to_string(&[0xFF, 0xFE, 0x00, 0xD8]).is_err());

        struct TempDirGuard(std::path::PathBuf);
        impl TempDirGuard {
            fn create_unique(prefix: &str) -> Self {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let dir = std::env::temp_dir()
                    .join(format!("{prefix}_{}_{nanos}_{seq}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }
        }
        impl Drop for TempDirGuard {
            #[expect(
                clippy::disallowed_methods,
                reason = "test fixture directory cleanup on drop"
            )]
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let _dir_guard = TempDirGuard::create_unique("wordx_span_bom");
        let dir = &_dir_guard.0;
        let path_le = dir.join("utf16le.txt");
        let path_u8 = dir.join("utf8bom.txt");
        std::fs::write(&path_le, &utf16_le).unwrap();
        std::fs::write(&path_u8, &utf8_bom).unwrap();
        assert_eq!(read_text_file_bom_aware(&path_le).unwrap(), sample);
        assert_eq!(read_text_file_bom_aware(&path_u8).unwrap(), sample);
    }

    fn first_start_event(xml: &str) -> quick_xml::events::BytesStart<'static> {
        let mut reader = quick_xml::Reader::from_str(xml);
        loop {
            match reader.read_event().unwrap() {
                quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e) => {
                    return e.into_owned();
                }
                quick_xml::events::Event::Eof => panic!("expected start/empty XML tag"),
                _ => {}
            }
        }
    }

    #[test]
    fn decodes_xml_attributes_lossy_and_strict_with_distinct_error_behavior() {
        let valid = first_start_event(r#"<w:t w:val="A &amp; B&#x20;C"/>"#);
        let attr = valid.attributes().next().unwrap().unwrap();
        assert_eq!(decode_attr_lossy(&attr), "A & B C");
        assert_eq!(
            attr_value_lossy(&valid, "w:val").as_deref(),
            Some("A & B C")
        );
        assert_eq!(
            attr_value_strict(&valid, "w:val").as_deref(),
            Some("A & B C")
        );
        assert_eq!(attr_value_lossy(&valid, "w:missing"), None);
        assert_eq!(attr_value_strict(&valid, "w:missing"), None);

        let malformed = first_start_event(r#"<w:t w:val="bad &unknown; entity"/>"#);
        let bad_attr = malformed.attributes().next().unwrap().unwrap();
        assert!(decode_attr_value(&bad_attr).is_err());
        assert_eq!(decode_attr_lossy(&bad_attr), "bad &unknown; entity");
        assert_eq!(
            attr_value_lossy(&malformed, "w:val").as_deref(),
            Some("bad &unknown; entity")
        );
        assert_eq!(attr_value_strict(&malformed, "w:val"), None);
    }

    #[test]
    fn parses_ooxml_on_off_strict_and_raw_variants() {
        let missing = first_start_event("<w:b/>");
        assert!(parse_on_off_strict(&missing));
        assert!(parse_on_off_raw(&missing));

        for disabled in [
            "0", " 0 ", "false", "FALSE", " False ", "off", "OFF", "\tOff\n",
        ] {
            let xml = format!(r#"<w:b w:val="{disabled}"/>"#);
            let ev = first_start_event(&xml);
            assert!(!parse_on_off_strict(&ev), "strict failed for {disabled:?}");
            assert!(!parse_on_off_raw(&ev), "raw failed for {disabled:?}");
        }

        for enabled in ["1", "true", "on", "yes", ""] {
            let xml = format!(r#"<w:b w:val="{enabled}"/>"#);
            let ev = first_start_event(&xml);
            assert!(parse_on_off_strict(&ev), "strict failed for {enabled:?}");
            assert!(parse_on_off_raw(&ev), "raw failed for {enabled:?}");
        }

        // Encoded '0' (&#x30;) is decoded to "0" by strict variant (false),
        // while raw variant inspects raw attribute bytes without decoding (true).
        let encoded_zero = first_start_event(r#"<w:b w:val="&#x30;"/>"#);
        assert!(!parse_on_off_strict(&encoded_zero));
        assert!(parse_on_off_raw(&encoded_zero));

        // Malformed entity fails strict decoding -> None -> true, and raw text != 0/false/off -> true.
        let malformed = first_start_event(r#"<w:b w:val="&bad;"/>"#);
        assert!(parse_on_off_strict(&malformed));
        assert!(parse_on_off_raw(&malformed));
    }

    #[test]
    fn extracts_xml_local_name_for_single_and_multi_colon_qnames() {
        assert_eq!(xml_local_name("document"), "document");
        assert_eq!(xml_local_name("w:document"), "document");
        assert_eq!(xml_local_name("r:Relationship"), "Relationship");
        assert_eq!(xml_local_name("Override"), "Override");
        // Multi-colon edge case: rfind(':') returns the segment after the last colon.
        assert_eq!(xml_local_name("a:b:c"), "c");
        assert_eq!(xml_local_name(""), "");
        assert_eq!(xml_local_name("w:"), "");
        assert_eq!(xml_local_name(":local"), "local");
    }
}
