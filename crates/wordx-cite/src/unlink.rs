use std::collections::HashSet;

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet};

use crate::CiteError;
use crate::detect::{CitationKind, classify_instr};

/// Filter specifying which citation manager fields should be converted to static text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlinkScope {
    All,
    Zotero,
    EndNote,
    Mendeley,
    NoteExpress,
}

impl UnlinkScope {
    pub fn matches(self, kind: CitationKind) -> bool {
        match self {
            Self::All => kind.is_citation_or_bib(),
            Self::Zotero => matches!(kind, CitationKind::ZoteroItem | CitationKind::ZoteroBibl),
            Self::EndNote => matches!(
                kind,
                CitationKind::EndNoteCite | CitationKind::EndNoteReflist
            ),
            Self::Mendeley => {
                matches!(
                    kind,
                    CitationKind::MendeleyLegacy | CitationKind::MendeleySdt
                )
            }
            Self::NoteExpress => matches!(
                kind,
                CitationKind::NoteExpressRef | CitationKind::NoteExpressBib
            ),
        }
    }
}

/// Summary of unlinked fields/controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlinkReport {
    pub fields_unlinked: usize,
    pub sdt_unlinked: usize,
}

/// Extended summary of unlinked fields, SDT controls, `ZOTERO_BREF_*` bookmarks,
/// and `ZOTERO_PREF_*` custom properties.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkFullReport {
    pub fields_unlinked: usize,
    pub sdt_unlinked: usize,
    pub bookmarks_unlinked: usize,
    pub prefs_removed: usize,
}

/// Surgically unlinks live citation/bibliography fields into static formatted runs
/// (preserving superscripts and paragraph styling 1:1) using descending byte spans.
pub fn unlink_citations(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
) -> Result<(String, UnlinkReport), CiteError> {
    let mut patches = PatchSet::new();
    let mut occupied = Vec::new();
    let fields_unlinked = collect_field_patches(index, scope, &mut patches, &mut occupied)?;
    let mut sdt_unlinked = 0usize;

    if scope.matches(CitationKind::MendeleySdt) {
        for sdt_span in &index.sdt_citation_spans {
            let slice = sdt_span.slice(xml);
            if let Some(inner) = extract_sdt_content(slice) {
                patches.replace(*sdt_span, inner);
                sdt_unlinked += 1;
            }
        }
    }

    let updated = patches.apply(xml)?;
    Ok((
        updated,
        UnlinkReport {
            fields_unlinked,
            sdt_unlinked,
        },
    ))
}

/// Surgically unlinks live citation/bibliography fields, Mendeley SDT controls, and
/// (when `scope` is `UnlinkScope::Zotero` or `UnlinkScope::All`) `ZOTERO_BREF_*`
/// bookmark wrappers while keeping formatted `<w:r>` runs intact 1:1.
pub fn unlink_citations_full(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
) -> Result<(String, UnlinkFullReport), CiteError> {
    let mut patches = PatchSet::new();
    let mut occupied_spans = Vec::new();
    let fields_unlinked = collect_field_patches(index, scope, &mut patches, &mut occupied_spans)?;

    let unlink_brefs = matches!(scope, UnlinkScope::Zotero | UnlinkScope::All);
    let mut bref_scan = if unlink_brefs {
        scan_zotero_bref_bookmarks(xml)?
    } else {
        ZoteroBrefScan::default()
    };

    let mut sdt_unlinked = 0usize;
    if scope.matches(CitationKind::MendeleySdt) {
        for sdt_span in &index.sdt_citation_spans {
            let slice = sdt_span.slice(xml);
            if let Some((gt, close)) = extract_sdt_content_bounds(slice) {
                let inner_abs_start = sdt_span.start + gt;
                let inner_abs_end = sdt_span.start + close;
                let inner = strip_brefs_in_slice(
                    &slice[gt..close],
                    inner_abs_start,
                    inner_abs_end,
                    &bref_scan.tag_spans,
                    &occupied_spans,
                )?;
                patches.replace(*sdt_span, inner);
                occupied_spans.push(*sdt_span);
                sdt_unlinked += 1;
            }
        }
    }

    if !bref_scan.tag_spans.is_empty() {
        bref_scan.tag_spans.sort_by_key(|s| (s.start, s.end));
        bref_scan.tag_spans.dedup();
        for bm_span in bref_scan.tag_spans {
            if !occupied_spans.iter().any(|s| spans_overlap(*s, bm_span)) {
                patches.delete(bm_span);
            }
        }
    }

    let report = UnlinkFullReport {
        fields_unlinked,
        sdt_unlinked,
        bookmarks_unlinked: bref_scan.bookmarks_unlinked,
        prefs_removed: 0,
    };

    if patches.is_empty() {
        return Ok((xml.to_string(), report));
    }

    let updated = patches.apply(xml)?;
    Ok((updated, report))
}

fn collect_field_patches(
    index: &DocumentIndex,
    scope: UnlinkScope,
    patches: &mut PatchSet,
    deleted_spans: &mut Vec<ByteSpan>,
) -> Result<usize, CiteError> {
    let mut fields_unlinked = 0usize;
    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !scope.matches(kind) {
            continue;
        }
        if !field.balanced {
            return Err(CiteError::UnbalancedField(field.index));
        }
        match (field.separate_run_span, field.end_run_span) {
            (Some(sep), Some(end)) => {
                // Delete [begin .. separate] and [end], preserving display runs intact.
                let head = ByteSpan {
                    start: field.begin_run_span.start,
                    end: sep.end,
                };
                patches.delete(head);
                patches.delete(end);
                deleted_spans.push(head);
                deleted_spans.push(end);
                fields_unlinked += 1;
            }
            (None, Some(_)) => {
                patches.delete(field.full_span);
                deleted_spans.push(field.full_span);
                fields_unlinked += 1;
            }
            _ => return Err(CiteError::UnbalancedField(field.index)),
        }
    }
    Ok(fields_unlinked)
}

#[derive(Default)]
struct ZoteroBrefScan {
    bookmarks_unlinked: usize,
    tag_spans: Vec<ByteSpan>,
}

fn scan_zotero_bref_bookmarks(xml: &str) -> Result<ZoteroBrefScan, CiteError> {
    if !xml.contains("ZOTERO_BREF_") {
        return Ok(ZoteroBrefScan::default());
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut zotero_bref_ids: HashSet<String> = HashSet::new();
    let mut non_bref_ids: HashSet<String> = HashSet::new();
    let mut start_spans: Vec<ByteSpan> = Vec::new();
    let mut end_candidates: Vec<(String, ByteSpan)> = Vec::new();
    let mut open_start: Option<(usize, Option<String>, bool)> = None;
    let mut open_end: Option<(usize, Option<String>)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => match e.local_name().as_ref() {
                "bookmarkStart" => {
                    let (id, is_bref) = extract_bookmark_start_meta(e);
                    open_start = Some((ev_start, id, is_bref));
                }
                "bookmarkEnd" => {
                    open_end = Some((ev_start, extract_bookmark_id(e)));
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.local_name().as_ref() {
                "bookmarkStart" => {
                    let (id, is_bref) = extract_bookmark_start_meta(e);
                    record_bookmark_start(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        id,
                        is_bref,
                        &mut start_spans,
                        &mut zotero_bref_ids,
                        &mut non_bref_ids,
                    );
                }
                "bookmarkEnd" => {
                    if let Some(id) = extract_bookmark_id(e) {
                        end_candidates.push((
                            id,
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                        ));
                    }
                }
                _ => {}
            },
            Event::End(ref e) => match e.local_name().as_ref() {
                "bookmarkStart" => {
                    if let Some((start, id, is_bref)) = open_start.take() {
                        record_bookmark_start(
                            ByteSpan { start, end: ev_end },
                            id,
                            is_bref,
                            &mut start_spans,
                            &mut zotero_bref_ids,
                            &mut non_bref_ids,
                        );
                    }
                }
                "bookmarkEnd" => {
                    if let Some((start, Some(id))) = open_end.take() {
                        end_candidates.push((id, ByteSpan { start, end: ev_end }));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    let bookmarks_unlinked = start_spans.len();
    let mut tag_spans = start_spans;
    for (id, span) in end_candidates {
        if zotero_bref_ids.contains(&id) && !non_bref_ids.contains(&id) {
            tag_spans.push(span);
        }
    }

    Ok(ZoteroBrefScan {
        bookmarks_unlinked,
        tag_spans,
    })
}

fn record_bookmark_start(
    span: ByteSpan,
    id: Option<String>,
    is_bref: bool,
    start_spans: &mut Vec<ByteSpan>,
    zotero_bref_ids: &mut HashSet<String>,
    non_bref_ids: &mut HashSet<String>,
) {
    if is_bref {
        start_spans.push(span);
        if let Some(id) = id {
            zotero_bref_ids.insert(id);
        }
    } else if let Some(id) = id {
        non_bref_ids.insert(id);
    }
}

fn extract_bookmark_start_meta(e: &BytesStart<'_>) -> (Option<String>, bool) {
    let mut id = None;
    let mut is_bref = false;
    for attr in e.attributes().flatten() {
        match attr.key.local_name().as_ref() {
            "id" => {
                let val = attr
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string());
                id = Some(val);
            }
            "name" => {
                is_bref = match attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                    Ok(cow) => cow.starts_with("ZOTERO_BREF_"),
                    Err(_) => attr.value.starts_with("ZOTERO_BREF_"),
                };
            }
            _ => {}
        }
    }
    (id, is_bref)
}

fn extract_bookmark_id(e: &BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "id" {
            let val = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            return Some(val);
        }
    }
    None
}

fn strip_brefs_in_slice(
    inner: &str,
    abs_start: usize,
    abs_end: usize,
    tag_spans: &[ByteSpan],
    occupied_spans: &[ByteSpan],
) -> Result<String, CiteError> {
    let mut inner_patches = PatchSet::new();
    for &bm in tag_spans {
        if bm.start >= abs_start
            && bm.end <= abs_end
            && !occupied_spans.iter().any(|s| spans_overlap(*s, bm))
        {
            inner_patches.delete(ByteSpan {
                start: bm.start - abs_start,
                end: bm.end - abs_start,
            });
        }
    }
    if inner_patches.is_empty() {
        Ok(inner.to_string())
    } else {
        Ok(inner_patches.apply(inner)?)
    }
}

fn spans_overlap(a: ByteSpan, b: ByteSpan) -> bool {
    a.start < b.end && b.start < a.end
}

fn extract_sdt_content_bounds(sdt_xml: &str) -> Option<(usize, usize)> {
    let open = sdt_xml.find("<w:sdtContent")?;
    let gt = sdt_xml[open..].find('>')? + open + 1;
    let close = sdt_xml.rfind("</w:sdtContent>")?;
    if gt <= close { Some((gt, close)) } else { None }
}

fn extract_sdt_content(sdt_xml: &str) -> Option<String> {
    let (gt, close) = extract_sdt_content_bounds(sdt_xml)?;
    Some(sdt_xml[gt..close].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_props::remove_zotero_prefs;

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{body}</w:document>"#
        )
    }

    #[test]
    fn unlinks_zotero_bref_bookmarks_preserving_nested_superscript_runs() {
        let doc = wrap_doc(concat!(
            "<w:body><w:p>",
            r#"<w:bookmarkStart w:id="0" w:name="_GoBack"/>"#,
            r#"<w:r><w:t>Climate change</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="0"/>"#,
            r#"<w:bookmarkStart w:id="1" w:name="ZOTERO_BREF_aBcDeF123456"/>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="1"/>"#,
            r#"<w:r><w:t>.</w:t></w:r>"#,
            "</w:p></w:body>",
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::Zotero).unwrap();

        assert_eq!(rep.fields_unlinked, 0);
        assert_eq!(rep.sdt_unlinked, 0);
        assert_eq!(rep.bookmarks_unlinked, 1);
        assert_eq!(rep.prefs_removed, 0);
        assert!(!unlinked.contains("ZOTERO_BREF_"));
        assert!(!unlinked.contains(r#"w:id="1""#));
        assert!(unlinked.contains(r#"w:name="_GoBack""#));
        assert!(unlinked.contains(r#"<w:vertAlign w:val="superscript"/>"#));

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.paragraphs[0].plain_text, "Climate change1,2.");
    }

    #[test]
    fn unlinks_zotero_bref_wrapping_and_inside_zotero_fields_without_overlap() {
        // 1. ZOTERO_BREF wraps an entire ADDIN ZOTERO_ITEM field
        let wrapped_field = concat!(
            r#"<w:bookmarkStart w:id="10" w:name="ZOTERO_BREF_wrap01"/>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1"} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:bookmarkEnd w:id="10"/>"#,
        );
        // 2. ZOTERO_BREF sits inside the display segment of an ADDIN ZOTERO_ITEM field
        let inner_disp_field = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c2"} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:bookmarkStart w:id="11" w:name="ZOTERO_BREF_disp02"/>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="11"/>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        // 3. ZOTERO_BREF sits inside the instruction segment (deleted range) of an ADDIN ZOTERO_ITEM field
        let inner_instr_field = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:bookmarkStart w:id="12" w:name="ZOTERO_BREF_instr03"/>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c3"} </w:instrText></w:r>"#,
            r#"<w:bookmarkEnd w:id="12"/>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );

        let doc = wrap_doc(&format!(
            "<w:body><w:p><w:r><w:t>Refs </w:t></w:r>{wrapped_field}<w:r><w:t>,</w:t></w:r>{inner_disp_field}<w:r><w:t>,</w:t></w:r>{inner_instr_field}</w:p></w:body>"
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::All).unwrap();

        assert_eq!(rep.fields_unlinked, 3);
        assert_eq!(rep.bookmarks_unlinked, 3);
        assert!(!unlinked.contains("ZOTERO_BREF_"));
        assert!(!unlinked.contains("bookmarkStart"));
        assert!(!unlinked.contains("bookmarkEnd"));

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[0].plain_text, "Refs 1,2,3");
    }

    #[test]
    fn endnote_scope_does_not_touch_zotero_bref_bookmarks() {
        let en_xml = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Smith, 2020)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let doc = wrap_doc(&format!(
            concat!(
                "<w:body><w:p>",
                r#"<w:bookmarkStart w:id="7" w:name="ZOTERO_BREF_keep7"/>"#,
                r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="7"/>"#,
                r#"<w:r><w:t xml:space="preserve"> </w:t></w:r>"#,
                "{}",
                "</w:p></w:body>",
            ),
            en_xml
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::EndNote).unwrap();

        assert_eq!(rep.fields_unlinked, 1);
        assert_eq!(rep.bookmarks_unlinked, 0);
        assert!(unlinked.contains(r#"w:name="ZOTERO_BREF_keep7""#));
        assert!(unlinked.contains(r#"<w:bookmarkEnd w:id="7"/>"#));
        assert!(unlinked.contains("(Smith, 2020)"));
        assert!(!unlinked.contains("ADDIN EN.CITE"));
    }

    #[test]
    fn unlink_full_with_remove_zotero_prefs_cleans_both_document_and_custom_xml() {
        let doc = wrap_doc(concat!(
            "<w:body><w:p>",
            r#"<w:bookmarkStart w:id="3" w:name="ZOTERO_BREF_xyz"/>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="3"/>"#,
            "</w:p></w:body>",
        ));
        let custom_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>payload</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="KeepProp"><vt:lpwstr>ok</vt:lpwstr></property>"#,
            r#"</Properties>"#,
        );

        let idx = DocumentIndex::parse(&doc).unwrap();
        let (doc_out, mut rep) = unlink_citations_full(&doc, &idx, UnlinkScope::Zotero).unwrap();
        let (custom_out, prefs_removed) = remove_zotero_prefs(custom_xml).unwrap();
        rep.prefs_removed = prefs_removed;

        assert_eq!(rep.bookmarks_unlinked, 1);
        assert_eq!(rep.prefs_removed, 1);
        assert!(!doc_out.contains("ZOTERO_BREF_"));
        assert!(!custom_out.contains("ZOTERO_PREF_1"));
        assert!(custom_out.contains("KeepProp"));
    }
}
