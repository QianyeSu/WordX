use std::collections::BTreeMap;

use wordx_review::accept::summarize_revisions_in_parts;
use wordx_review::comments::{
    add_comment_with_range_and_extensible, delete_comment_with_extensible,
};
use wordx_review::{
    CommentExportOptions, MergeFeedbackOptions, NoteKind, ParaSelector, PartValidationScan,
    RevisionFilter, accept_all_revisions, accept_revisions, add_bookmark, convert_note,
    delete_bookmark, delete_note_with_opts, export_comments_threads, list_bookmarks, list_notes,
    list_revisions, merge_coauthor_feedback, parse_comments_full, reject_revisions,
    scan_and_clean_review_colors, strip_comment_entries_from_content_types,
    strip_comment_entries_from_rels, strip_comments_from_document_xml,
};
use wordx_review::{MergePackageRead, MergePackageWrite, ReviewError};
use wordx_span::{DocumentIndex, verify_well_formed_part_xml, verify_well_formed_xml};

#[derive(Clone, Default)]
struct MemPkg {
    parts: BTreeMap<String, Vec<u8>>,
}

impl MemPkg {
    fn with_xml(parts: &[(&str, &str)]) -> Self {
        let mut m = Self::default();
        for (k, v) in parts {
            m.parts.insert((*k).to_string(), v.as_bytes().to_vec());
        }
        m
    }
}

impl MergePackageRead for MemPkg {
    fn has_part(&self, name: &str) -> bool {
        self.parts.contains_key(name)
    }
    fn part_names(&self) -> Vec<String> {
        self.parts.keys().cloned().collect()
    }
    fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
        let bytes = self
            .parts
            .get(name)
            .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))?;
        String::from_utf8(bytes.clone()).map_err(|e| ReviewError::Edit(e.to_string()))
    }
    fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
        self.parts
            .get(name)
            .cloned()
            .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))
    }
}

impl MergePackageWrite for MemPkg {
    fn set_part_string(&mut self, name: &str, content: &str) {
        self.parts
            .insert(name.to_string(), content.as_bytes().to_vec());
    }
    fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
        self.parts.insert(name.to_string(), data);
    }
}

#[test]
fn accept_trpr_ins_with_trpr_change_and_reject_empty_trpr_change_do_not_crash() {
    let doc_ins = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
        r#"<w:tr><w:trPr><w:ins w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"/><w:trPrChange w:id="2" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:trPr><w:tblHeader/></w:trPr></w:trPrChange></w:trPr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc_ins).unwrap();
    let (acc, rep) = accept_all_revisions(doc_ins, &idx).unwrap();
    verify_well_formed_part_xml(&acc).unwrap();
    assert_eq!(rep.ins_unwrapped, 1);
    assert_eq!(rep.prop_changes_removed, 1);
    assert!(!acc.contains("<w:trPrChange"));
    assert!(!acc.contains("<w:ins"));

    let doc_del = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
        r#"<w:tr><w:trPr><w:del w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"/><w:trPrChange w:id="2" w:author="Alice" w:date="2026-12-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl></w:body></w:document>"#,
    );
    let idx_del = DocumentIndex::parse(doc_del).unwrap();
    let (rej, rep_r) =
        reject_revisions(doc_del, &idx_del, &RevisionFilter::default(), true).unwrap();
    verify_well_formed_part_xml(&rej).unwrap();
    assert_eq!(rep_r.del_restored, 1);
    assert_eq!(rep_r.prop_changes_removed, 1);
    assert!(!rej.contains("<w:del"));
    assert!(!rej.contains("<w:trPrChange"));
}

#[test]
fn nested_unmatched_del_or_move_from_prevents_deltext_reversion() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:del w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:del w:id="2" w:author="Bob" w:date="2026-12-01T01:00:00Z"><w:r><w:delText>kept deleted</w:delText></w:r></w:del></w:del></w:p>"#,
        r#"<w:p><w:moveFrom w:id="3" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:ins w:id="4" w:author="Carol" w:date="2026-12-01T01:00:00Z"><w:del w:id="5" w:author="Bob" w:date="2026-12-01T02:00:00Z"><w:r><w:delText>still moved</w:delText></w:r></w:del></w:ins></w:moveFrom></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let bob = RevisionFilter {
        ids: Vec::new(),
        author: Some("Bob".to_string()),
    };
    let (rej_bob, _) = reject_revisions(doc, &idx, &bob, false).unwrap();
    verify_well_formed_part_xml(&rej_bob).unwrap();
    assert!(!rej_bob.contains("<w:t>kept deleted</w:t>"));
    assert!(rej_bob.contains("<w:delText>kept deleted</w:delText>"));
    assert!(!rej_bob.contains("<w:t>still moved</w:t>"));
    assert!(rej_bob.contains("<w:delText>still moved</w:delText>"));
}

#[test]
fn accept_unescapes_author_and_handles_numbering_and_cell_revisions() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/><w:numberingChange w:id="1" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z" w:original="%1."/></w:numPr></w:pPr><w:ins w:id="2" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Item</w:t></w:r></w:ins></w:p>"#,
        r#"<w:tbl><w:tr>"#,
        r#"<w:tc><w:tcPr><w:cellIns w:id="3" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z"/></w:tcPr><w:p><w:r><w:t>NewCell</w:t></w:r></w:p></w:tc>"#,
        r#"<w:tc><w:tcPr><w:cellDel w:id="4" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z"/></w:tcPr><w:p><w:r><w:t>OldCell</w:t></w:r></w:p></w:tc>"#,
        r#"<w:tc><w:tcPr><w:cellMerge w:id="5" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z" w:vMerge="rest"/></w:tcPr><w:p><w:r><w:t>MergedCell</w:t></w:r></w:p></w:tc>"#,
        r#"</w:tr></w:tbl>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let entries = list_revisions(doc, &idx);
    assert_eq!(entries.len(), 5);
    assert!(entries.iter().all(|e| e.author == "O'Brien & Co"));
    assert!(entries.iter().any(|e| e.kind == "numberingChange"));
    assert!(entries.iter().any(|e| e.kind == "cellIns"));
    assert!(entries.iter().any(|e| e.kind == "cellDel"));
    assert!(entries.iter().any(|e| e.kind == "cellMerge"));

    let summary =
        summarize_revisions_in_parts(&[("word/document.xml", doc)], Some("O'Brien & Co")).unwrap();
    assert_eq!(summary.total_revisions, 5);

    let filter = RevisionFilter {
        ids: Vec::new(),
        author: Some("O'Brien & Co".to_string()),
    };
    let (acc, rep_a) = accept_revisions(doc, &idx, &filter).unwrap();
    verify_well_formed_part_xml(&acc).unwrap();
    assert!(!acc.contains("numberingChange"));
    assert!(!acc.contains("cellIns"));
    assert!(!acc.contains("cellDel"));
    assert!(!acc.contains("cellMerge"));
    assert!(acc.contains("NewCell"));
    assert!(!acc.contains("OldCell"));
    assert!(acc.contains("MergedCell"));
    assert!(rep_a.prop_changes_removed >= 2);

    let (rej, _) = reject_revisions(doc, &idx, &filter, false).unwrap();
    verify_well_formed_part_xml(&rej).unwrap();
    assert!(!rej.contains("numberingChange"));
    assert!(!rej.contains("cellIns"));
    assert!(!rej.contains("cellDel"));
    assert!(!rej.contains("cellMerge"));
    assert!(!rej.contains("NewCell"));
    assert!(rej.contains("OldCell"));
    assert!(rej.contains("MergedCell"));
}

#[test]
fn accept_del_ins_deltext_hazard_and_nested_run_txbx_and_exact_comment_strip() {
    let doc_hazard = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t xml:space="preserve">Alpha </w:t></w:r><w:del w:id="1" w:author="A" w:date="2026-12-01T00:00:00Z"><w:ins w:id="2" w:author="B" w:date="2026-12-01T00:00:00Z"><w:r><w:delText xml:space="preserve">   </w:delText></w:r></w:ins></w:del><w:ins w:id="3" w:author="B" w:date="2026-12-01T00:00:00Z"><w:r><w:t xml:space="preserve"> </w:t></w:r></w:ins><w:r><w:t>beta</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_h = DocumentIndex::parse(doc_hazard).unwrap();
    let (_acc_h, rep_h) = accept_all_revisions(doc_hazard, &idx_h).unwrap();
    // Original text had "Alpha beta" (0 double spaces) because "   " inside <w:del><w:ins><w:delText>
    // has ins_depth > 0, while final text has "Alpha  beta" -> H002 must fire!
    assert!(rep_h.hazards.iter().any(|h| h.code == "H002"));

    let doc_nested = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">"#,
        r#"<w:body><w:p>"#,
        r#"<w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:commentReference w:id="1"/><w:drawing><wp:inline><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:commentReference w:id="2"/><w:t>Box</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing><w:commentReference w:id="3"/></w:r>"#,
        r#"<w:hyperlink><w:r><w:drawing><wp:inline><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>BoxInLink</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:hyperlink>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let (stripped, count) = strip_comments_from_document_xml(doc_nested).unwrap();
    assert_eq!(count, 3);
    assert!(!stripped.contains("commentReference"));
    assert!(stripped.contains("<w:drawing>"));
    assert!(stripped.contains("<w:t>Box</w:t>"));
    verify_well_formed_part_xml(&stripped).unwrap();

    let (cleaned_colors, cleaned_runs, rem_runs) =
        scan_and_clean_review_colors(doc_nested, true).unwrap();
    assert_eq!(cleaned_runs, 3);
    assert_eq!(rem_runs, 0);
    assert!(!cleaned_colors.contains(r#"w:val="FF0000""#));
    verify_well_formed_part_xml(&cleaned_colors).unwrap();

    let rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"></Relationship>"#,
        r#"<Relationship Id="rId2" Type="http://schemas.microsoft.com/office/2011/relationships/commentsExtended" Target="/word/commentsExtended.xml"/>"#,
        r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="customXml/my_comments_backup.xml"/>"#,
        r#"</Relationships>"#,
    );
    let rels_out = strip_comment_entries_from_rels(rels).unwrap();
    assert!(!rels_out.contains("rId1"));
    assert!(!rels_out.contains("rId2"));
    assert!(rels_out.contains("my_comments_backup.xml"));
    verify_well_formed_part_xml(&rels_out).unwrap();

    let ct = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        r#"<Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"></Override>"#,
        r#"<Override PartName="/word/commentsIds.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.commentsIds+xml"/>"#,
        r#"<Override PartName="/customXml/comments.xml" ContentType="application/xml"/>"#,
        r#"</Types>"#,
    );
    let ct_out = strip_comment_entries_from_content_types(ct).unwrap();
    assert!(!ct_out.contains("/word/comments.xml"));
    assert!(!ct_out.contains("/word/commentsIds.xml"));
    assert!(ct_out.contains("/customXml/comments.xml"));
    verify_well_formed_part_xml(&ct_out).unwrap();
}

#[test]
fn comments_unescaping_skips_deleted_fallback_preserves_attrs_and_nested_runs() {
    let comments_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
        r#"<w:comment w:id="&#x31;" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z" w:initials="O&amp;C">"#,
        r#"<w:p w14:paraId="AAAA0001"><w:r><w:t>Live </w:t></w:r><w:del><w:r><w:t>DelOld</w:t></w:r></w:del><w:moveFrom><w:r><w:t>MovedOld</w:t></w:r></w:moveFrom><mc:Fallback><w:r><w:t>FbText</w:t></w:r></mc:Fallback><w:r><w:t>note</w:t></w:r></w:p>"#,
        r#"</w:comment></w:comments>"#,
    );
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
        r#"<w:body><w:p w14:paraId="11111111" custom="a>b"><w:commentRangeStart w:id="&#x31;"/><w:r><w:t xml:space="preserve">Keep </w:t></w:r><w:moveFrom><w:r><w:t>Moved </w:t></w:r></w:moveFrom><mc:Fallback><w:r><w:t>Fb </w:t></w:r></mc:Fallback><w:r><w:t>text</w:t></w:r><w:commentRangeEnd w:id="&#x31;"/><w:r><w:commentReference w:id="&#x31;"/></w:r></w:p>"#,
        r#"<w:p w14:paraId="22222222" custom="a>b"/>"#,
        r#"</w:body></w:document>"#,
    );
    let parsed = parse_comments_full(comments_xml, doc_xml, None).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].id, "1");
    assert_eq!(parsed[0].author, "O'Brien & Co");
    assert_eq!(parsed[0].initials, "O&C");
    assert_eq!(parsed[0].text, "Live note");
    assert_eq!(parsed[0].anchored_text.as_deref(), Some("Keep text"));

    // add_comment_with_range_and_extensible on self-closing <w:p .../> and <w:p custom="a>b"> preserves attributes
    let (added, _) = add_comment_with_range_and_extensible(
        doc_xml,
        Some(comments_xml),
        None,
        None,
        None,
        &ParaSelector::Index(1),
        None,
        None,
        "On empty para",
        "O'Brien & Co",
        None,
        None,
        Some("2026-12-01T01:00:00Z"),
    )
    .unwrap();
    verify_well_formed_part_xml(&added.updated_doc_xml).unwrap();
    assert!(
        added
            .updated_doc_xml
            .contains(r#"<w:p w14:paraId="22222222" custom="a>b">"#)
    );

    // delete_comment_with_extensible preserves sibling <w:noBreakHyphen/> and nested <w:r> inside <w:txbxContent>
    let doc_nested_del = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">"#,
        r#"<w:body><w:p>"#,
        r#"<w:commentRangeStart w:id="1"/>"#,
        r#"<w:r><w:noBreakHyphen/><w:commentReference w:id="1"/></w:r>"#,
        r#"<w:r><w:commentReference w:id="1"/><w:drawing><wp:inline><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:commentReference w:id="1"/></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing><w:commentReference w:id="1"/></w:r>"#,
        r#"<w:commentRangeEnd w:id="1"/>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let (del_res, _) =
        delete_comment_with_extensible(doc_nested_del, comments_xml, None, None, None, "1", true)
            .unwrap();
    verify_well_formed_part_xml(&del_res.updated_doc_xml).unwrap();
    assert!(del_res.updated_doc_xml.contains("<w:noBreakHyphen/>"));
    assert!(del_res.updated_doc_xml.contains("<w:drawing>"));
    assert!(!del_res.updated_doc_xml.contains("commentReference"));

    // Sanity check export_comments_threads with unescaped author
    let rep = export_comments_threads(
        doc_xml,
        Some(comments_xml),
        None,
        &CommentExportOptions::default(),
    )
    .unwrap();
    assert_eq!(rep.threads[0].author, "O'Brien & Co");
}

#[test]
fn merge_feedback_handles_textbox_multiparacomments_ns_remaps_dedup_and_escaping() {
    let base_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Box host</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002" custom="a>b"><w:r><w:t>Second para</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000003"><w:r><w:t>Third para</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000004"><w:bookmarkStart w:id="1" w:name="BmShared"/><w:r><w:t>Anchor para</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let into_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Box host</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002" custom="a>b"><w:commentRangeStart w:id="1"/><w:r><w:t>Second para</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000003"><w:r><w:t>Third para</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000004"><w:bookmarkStart w:id="1" w:name="BmShared"/><w:r><w:t>Anchor para</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let into_comments = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
        r#"<w:comment w:id="1" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z" w:initials="OB"><w:p w14:paraId="AAAA0001"><w:r><w:t>Shared span note</w:t></w:r></w:p></w:comment>"#,
        r#"</w:comments>"#,
    );
    let into_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
    let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

    // `from` adds a textbox (with 2 inner <w:p>s, <wp:docPr id="1"/>, <m:oMath>, xmlns:m/wp/wps/w15) in p0,
    // a cross-paragraph move range + colliding bookmark + hyperlink rId1 across p1 & p2,
    // and adds two identical-text comments from "O'Brien & Co" on p1 and p2!
    let from_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14 w15"><w:body>"#,
        r#"<w:p w14:paraId='0000000&#x31;'><w:r><w:t>Box host</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Box1"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000002"><w:r><w:t>Box A</w:t></w:r></w:p><w:p w14:paraId="99990001"><w:r><w:t>Box B</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
        r#"<w:p w14:paraId="00000002" custom="a>b"><w:commentRangeStart w:id="10"/><w:bookmarkStart w:id="1" w:name="BmShared"/><w:moveFromRangeStart w:id="5" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z" w:name="mv"/><w:moveFrom w:id="6" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Second para</w:t></w:r></w:moveFrom><w:commentRangeEnd w:id="10"/><w:r><w:commentReference w:id="10"/></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000003"><w:commentRangeStart w:id="11"/><w:moveFromRangeEnd w:id="5"/><w:bookmarkEnd w:id="1"/><w:hyperlink r:id="rId1"><w:r><w:t>Third para</w:t></w:r></w:hyperlink><w:commentRangeEnd w:id="11"/><w:r><w:commentReference w:id="11"/></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000004"><w:bookmarkStart w:id="1" w:name="BmShared"/><w:r><w:t>Anchor para</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let from_comments = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
        r#"<w:comment w:id="10" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T02:00:00Z" w:initials="O&amp;C"><w:p w14:paraId="BBBB0001"><w:r><w:t>Same text</w:t></w:r></w:p></w:comment>"#,
        r#"<w:comment w:id="11" w:author="O&apos;Brien &amp; Co" w:date="2026-12-01T02:00:00Z" w:initials="O&amp;C"><w:p w14:paraId="BBBB0002"><w:r><w:t>Same text</w:t></w:r></w:p></w:comment>"#,
        r#"</w:comments>"#,
    );
    let from_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/></Relationships>"#;

    let base_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let mut into_pkg = MemPkg::with_xml(&[
        ("word/document.xml", into_doc),
        ("word/comments.xml", into_comments),
        ("word/_rels/document.xml.rels", into_rels),
        ("[Content_Types].xml", ct),
    ]);
    let from_pkg = MemPkg::with_xml(&[
        ("word/document.xml", from_doc),
        ("word/comments.xml", from_comments),
        ("word/_rels/document.xml.rels", from_rels),
    ]);

    let rep = merge_coauthor_feedback(
        &base_pkg,
        &mut into_pkg,
        &from_pkg,
        &MergeFeedbackOptions::default(),
    )
    .unwrap();
    assert_eq!(rep.merged_paragraphs, 3);
    assert_eq!(rep.comments_imported, 2);

    let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
    verify_well_formed_part_xml(&merged_doc).unwrap();
    let merged_idx = DocumentIndex::parse(&merged_doc).unwrap();
    assert!(merged_idx.ignorable_ok);
    assert!(merged_idx.revision_stats.unpaired_move_markers.is_empty());
    assert!(
        PartValidationScan::scan("word/document.xml", &merged_doc)
            .bookmark_issues
            .is_empty()
    );
    // Must not keep duplicate w14:paraId="00000002" inside textbox
    assert!(
        merged_doc.matches(r#"w14:paraId="00000002""#).count() <= 1,
        "duplicate w14:paraId in {merged_doc}"
    );
    // Hyperlink remapped away from rId1 (styles.xml)
    assert!(!merged_doc.contains(r#"<w:hyperlink r:id="rId1">"#));
    let merged_rels = into_pkg
        .read_part_string("word/_rels/document.xml.rels")
        .unwrap();
    assert!(merged_rels.contains("https://example.org"));

    let merged_comments = into_pkg.read_part_string("word/comments.xml").unwrap();
    assert!(!merged_comments.contains("&amp;apos;"));
    let parsed_c = parse_comments_full(&merged_comments, &merged_doc, None).unwrap();
    assert_eq!(parsed_c.len(), 3);
    assert_eq!(parsed_c[1].author, "O'Brien & Co");
    assert_eq!(parsed_c[1].initials, "O&C");
    // Multi-paragraph `into` comment id="1" must keep Start on Second para (p3 post-splice) and End on Third para (p4 post-splice)
    assert_eq!(parsed_c[0].para_idx, Some(3));
    assert_eq!(parsed_c[1].para_idx, Some(3));
    assert_eq!(parsed_c[2].para_idx, Some(4));
}

#[test]
fn footnotes_protects_separators_syncs_ns_and_skips_deleted_fallback_prchange() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">"#,
        r#"<w:body><w:p>"#,
        r#"<w:del><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r></w:del>"#,
        r#"<w:moveFrom><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r></w:moveFrom>"#,
        r#"<mc:Fallback><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r></mc:Fallback>"#,
        r#"<w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r>"#,
        r#"<w:r><w:noBreakHyphen/><w:footnoteReference w:id="2"/></w:r>"#,
        r#"<w:r><w:drawing><wp:inline><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:footnoteReference w:id="2"/></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing><w:footnoteReference w:id="2"/></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let notes = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14">"#,
        r#"<w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote>"#,
        r#"<w:footnote w:type="continuationSeparator" w:id="0"><w:p/></w:footnote>"#,
        r#"<w:footnote w:id="1"><w:p w14:paraId="11111111"><w:pPr><w:pStyle w:val="FootnoteText"/><w:pPrChange w:id="9" w:author="A"><w:pPr><w:pStyle w:val="FootnoteText"/></w:pPr></w:pPrChange></w:pPr><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteRef/></w:r><w:del><w:r><w:t>DelNote</w:t></w:r></w:del><w:moveFrom><w:r><w:t>MoveNote</w:t></w:r></w:moveFrom><mc:Fallback><w:r><w:t>FbNote</w:t></w:r></mc:Fallback><w:r><w:t>LiveNote</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p></w:footnote>"#,
        r#"<w:footnote w:id="2"><w:p><w:r><w:t>SecondNote</w:t></w:r></w:p></w:footnote>"#,
        r#"</w:footnotes>"#,
    );

    // 1. Protect id=0 separator
    assert!(delete_note_with_opts(doc, notes, 0, NoteKind::Footnote, false).is_err());

    // 2. list_notes skips del/moveFrom/Fallback
    let listed = list_notes(notes, doc, NoteKind::Footnote).unwrap();
    assert_eq!(listed[0].text, "LiveNote");
    assert_eq!(listed[0].para_idx, Some(0));

    // 3. convert_note syncs xmlns:* / mc:Ignorable and skips del/moveFrom/Fallback/PrChange
    let conv = convert_note(doc, notes, None, NoteKind::Endnote, Some(1), false).unwrap();
    verify_well_formed_part_xml(&conv.updated_dest_notes_xml).unwrap();
    let dest_idx = DocumentIndex::parse(&conv.updated_dest_notes_xml).unwrap();
    assert!(dest_idx.ignorable_ok);
    assert!(conv.updated_dest_notes_xml.contains("<w:pPrChange"));
    assert!(
        conv.updated_dest_notes_xml
            .contains(r#"<w:pPrChange w:id="9" w:author="A"><w:pPr><w:pStyle w:val="FootnoteText"/></w:pPr></w:pPrChange>"#)
    );
    assert!(conv.updated_doc_xml.contains(r#"<w:del><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r></w:del>"#));

    // 4. delete_note_with_opts preserves sibling <w:noBreakHyphen/> and outer <w:drawing> on nested <w:r>
    let (del_doc, _) = delete_note_with_opts(doc, notes, 2, NoteKind::Footnote, false).unwrap();
    verify_well_formed_part_xml(&del_doc).unwrap();
    assert!(del_doc.contains("<w:noBreakHyphen/>"));
    assert!(del_doc.contains("<w:drawing>"));
    assert!(!del_doc.contains(r#"w:footnoteReference w:id="2""#));
}

#[test]
fn bookmarks_case_insensitive_dup_trim_id_open_tag_gt_and_sibling_end() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p custom="a>b"><w:bookmarkStart w:id=" 9 " w:name="SecResults"/><w:bookmarkEnd w:id=" 9 "/><w:r><w:t>Body</w:t></w:r></w:p>"#,
        r#"<w:p><w:bookmarkStart w:id="5" w:name="BmA"/><w:bookmarkStart w:id="5" w:name="BmOther"/><w:r><w:t>Shared</w:t></w:r><w:bookmarkEnd w:id="5"/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    // Case-insensitive duplicate rejection
    assert!(add_bookmark(doc, &ParaSelector::Index(0), "secresults", None).is_err());

    // <w:p custom="a>b"> + trimmed w:id=" 9 " -> next id 10
    let added = add_bookmark(doc, &ParaSelector::Index(0), "NewBm", None).unwrap();
    verify_well_formed_part_xml(&added.updated_doc_xml).unwrap();
    assert_eq!(added.id, "10");

    // Deleting BmA preserves surviving sibling <w:bookmarkEnd w:id="5"/> for BmOther
    let del = delete_bookmark(doc, Some("BmA"), None).unwrap();
    verify_well_formed_part_xml(&del.updated_doc_xml).unwrap();
    assert_eq!(del.removed_starts, 1);
    assert_eq!(del.removed_ends, 0);
    assert!(
        PartValidationScan::scan("word/document.xml", &del.updated_doc_xml)
            .bookmark_issues
            .is_empty()
    );
    let remaining = list_bookmarks(&del.updated_doc_xml, false).unwrap();
    assert!(remaining.iter().any(|b| b.name == "BmOther" && b.paired));
}

#[test]
fn add_comment_with_range_preserves_self_closing_end_para_attrs() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
        r#"<w:body><w:p w14:paraId="11111111" custom="x"/><w:p w14:paraId="22222222" custom="y"/></w:body></w:document>"#,
    );
    let (res, _) = add_comment_with_range_and_extensible(
        doc,
        None,
        None,
        None,
        None,
        &ParaSelector::Index(0),
        Some(&ParaSelector::Index(1)),
        None,
        "Span empty paras",
        "Reviewer",
        None,
        None,
        Some("2026-12-01T00:00:00Z"),
    )
    .unwrap();
    verify_well_formed_part_xml(&res.updated_doc_xml).unwrap();
    assert!(
        res.updated_doc_xml
            .contains(r#"<w:p w14:paraId="11111111" custom="x">"#)
    );
    assert!(
        res.updated_doc_xml
            .contains(r#"<w:p w14:paraId="22222222" custom="y">"#)
    );
    verify_well_formed_xml(&res.updated_comments_xml).unwrap();
}

#[test]
fn merge_feedback_isolates_textbox_edits_and_remaps_media_and_multiparacomments() {
    let base_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Txbx"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:r><w:t>Inner A</w:t></w:r></w:p><w:p w14:paraId="00000011"><w:r><w:t>Inner B</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:r><w:t>Body two</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    // `into` edits Inner A only (no outer edit).
    let into_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Txbx"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:ins w:id="1" w:author="A" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Into </w:t></w:r></w:ins><w:r><w:t>Inner A</w:t></w:r></w:p><w:p w14:paraId="00000011"><w:r><w:t>Inner B</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:r><w:t>Body two</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let into_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#;
    let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

    // `from` edits Inner B only, adds image + multi-paragraph comment from Inner B to Body two.
    let from_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer text</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Txbx"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:r><w:t>Inner A</w:t></w:r></w:p><w:p w14:paraId="00000011"><w:commentRangeStart w:id="5"/><w:ins w:id="2" w:author="B" w:date="2026-12-01T00:00:00Z"><w:r><w:t>From </w:t></w:r></w:ins><w:r><w:t>Inner B</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="2" name="Pic"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:r><w:t>Body two</w:t></w:r><w:commentRangeEnd w:id="5"/><w:r><w:commentReference w:id="5"/></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let from_comments = r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:comment w:id="5" w:author="B" w:date="2026-12-01T00:00:00Z" w:initials="B"><w:p w14:paraId="CCCC0001"><w:r><w:t>Span across</w:t></w:r></w:p></w:comment></w:comments>"#;
    let from_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#;

    let base_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let mut into_pkg = MemPkg::with_xml(&[
        ("word/document.xml", into_doc),
        ("word/_rels/document.xml.rels", into_rels),
        ("[Content_Types].xml", ct),
    ]);
    into_pkg.set_part_bytes("word/media/image1.png", b"INTO_PNG".to_vec());

    let mut from_pkg = MemPkg::with_xml(&[
        ("word/document.xml", from_doc),
        ("word/comments.xml", from_comments),
        ("word/_rels/document.xml.rels", from_rels),
    ]);
    from_pkg.set_part_bytes("word/media/image1.png", b"FROM_PNG".to_vec());

    let rep = merge_coauthor_feedback(
        &base_pkg,
        &mut into_pkg,
        &from_pkg,
        &MergeFeedbackOptions::default(),
    )
    .unwrap();
    assert!(rep.conflicts.is_empty(), "{:?}", rep.conflicts);
    assert_eq!(rep.merged_paragraphs, 1);
    assert_eq!(rep.comments_imported, 1);

    let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
    verify_well_formed_part_xml(&merged_doc).unwrap();
    let idx = DocumentIndex::parse(&merged_doc).unwrap();
    assert!(
        idx.paragraphs
            .iter()
            .any(|p| p.final_text == "Into Inner A")
    );
    assert!(
        idx.paragraphs
            .iter()
            .any(|p| p.final_text == "From Inner B")
    );
    assert!(into_pkg.has_part("word/media/image2.png"));
    assert_eq!(
        into_pkg.read_part_bytes("word/media/image1.png").unwrap(),
        b"INTO_PNG"
    );
    assert_eq!(
        into_pkg.read_part_bytes("word/media/image2.png").unwrap(),
        b"FROM_PNG"
    );
    let parsed_c = parse_comments_full(
        &into_pkg.read_part_string("word/comments.xml").unwrap(),
        &merged_doc,
        None,
    )
    .unwrap();
    assert_eq!(parsed_c.len(), 1);
}

#[test]
fn strip_comments_handles_run_containing_both_range_marker_and_reference() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
        r#"<w:r><w:commentRangeStart w:id="1"/><w:t>Hello</w:t></w:r>"#,
        r#"<w:r><w:commentRangeEnd w:id="1"/><w:commentReference w:id="1"/></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let (stripped, count) = strip_comments_from_document_xml(doc).unwrap();
    assert_eq!(count, 3);
    assert!(!stripped.contains("commentRange"));
    assert!(!stripped.contains("commentReference"));
    verify_well_formed_part_xml(&stripped).unwrap();
}

#[test]
fn merge_feedback_preserves_inner_textbox_comment_when_outer_para_spliced() {
    let base_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer base</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Txbx"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:r><w:t>Inner box</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    // `into` has an existing comment anchored on the inner textbox paragraph (`p1`) without editing text.
    let into_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Outer base</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Txbx"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:commentRangeStart w:id="1"/><w:r><w:t>Inner box</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let into_comments = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">"#,
        r#"<w:comment w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z" w:initials="A"><w:p w14:paraId="AAAA0001"><w:r><w:t>Keep inner note</w:t></w:r></w:p></w:comment>"#,
        r#"</w:comments>"#,
    );
    // `from` edits outer paragraph text while keeping the textbox.
    let from_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:ins w:id="1" w:author="Bob" w:date="2026-12-01T01:00:00Z"><w:r><w:t>Updated </w:t></w:r></w:ins><w:r><w:t>Outer base</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Txbx"/><wps:wsp><wps:txbx><w:txbxContent><w:p w14:paraId="00000010"><w:r><w:t>Inner box</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let base_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let mut into_pkg = MemPkg::with_xml(&[
        ("word/document.xml", into_doc),
        ("word/comments.xml", into_comments),
    ]);
    let from_pkg = MemPkg::with_xml(&[("word/document.xml", from_doc)]);

    let rep = merge_coauthor_feedback(
        &base_pkg,
        &mut into_pkg,
        &from_pkg,
        &MergeFeedbackOptions::default(),
    )
    .unwrap();
    assert_eq!(rep.merged_paragraphs, 1);

    let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
    verify_well_formed_part_xml(&merged_doc).unwrap();
    let parsed_c = parse_comments_full(
        &into_pkg.read_part_string("word/comments.xml").unwrap(),
        &merged_doc,
        None,
    )
    .unwrap();
    assert_eq!(parsed_c.len(), 1);
    assert_eq!(parsed_c[0].para_idx, Some(1));
    assert_eq!(parsed_c[0].anchored_text.as_deref(), Some("Inner box"));
}

#[test]
fn merge_feedback_remaps_hyperlink_anchor_before_colliding_bookmark() {
    let base_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>Link para</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:r><w:t>Target para</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000003"><w:bookmarkStart w:id="1" w:name="secTarget"/><w:r><w:t>Existing</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let from_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:hyperlink w:anchor="sectarget"><w:r><w:t>Link para</w:t></w:r></w:hyperlink></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:bookmarkStart w:id="1" w:name="SecTarget"/><w:r><w:t>Target para</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"<w:p w14:paraId="00000003"><w:bookmarkStart w:id="1" w:name="secTarget"/><w:r><w:t>Existing</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let base_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let mut into_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let from_pkg = MemPkg::with_xml(&[("word/document.xml", from_doc)]);

    let rep = merge_coauthor_feedback(
        &base_pkg,
        &mut into_pkg,
        &from_pkg,
        &MergeFeedbackOptions::default(),
    )
    .unwrap();
    assert_eq!(rep.merged_paragraphs, 2);
    let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
    verify_well_formed_part_xml(&merged_doc).unwrap();
    assert!(merged_doc.contains(r#"w:name="SecTarget_m1""#));
    assert!(merged_doc.contains(r#"w:anchor="SecTarget_m1""#));
}

#[test]
fn merge_feedback_skips_deleted_comment_markers_and_bookmarks_trims_id_on_delete() {
    let base_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:r><w:t>One</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:r><w:t>Two</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let from_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
        r#"<w:p w14:paraId="00000001"><w:del><w:commentRangeStart w:id="10"/><w:r><w:delText>Old</w:delText></w:r></w:del><w:r><w:t>One</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="00000002"><w:commentRangeStart w:id="10"/><w:r><w:t>Two</w:t></w:r><w:commentRangeEnd w:id="10"/><w:r><w:commentReference w:id="10"/></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let from_comments = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:comment w:id="10" w:author="B" w:date="2026-12-01T00:00:00Z" w:initials="B"><w:p w14:paraId="AAAA0001"><w:r><w:t>Live anchor</w:t></w:r></w:p></w:comment></w:comments>"#,
    );
    let base_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let mut into_pkg = MemPkg::with_xml(&[("word/document.xml", base_doc)]);
    let from_pkg = MemPkg::with_xml(&[
        ("word/document.xml", from_doc),
        ("word/comments.xml", from_comments),
    ]);
    let rep = merge_coauthor_feedback(
        &base_pkg,
        &mut into_pkg,
        &from_pkg,
        &MergeFeedbackOptions {
            comments_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep.comments_imported, 1);
    let merged_doc = into_pkg.read_part_string("word/document.xml").unwrap();
    let parsed_c = parse_comments_full(
        &into_pkg.read_part_string("word/comments.xml").unwrap(),
        &merged_doc,
        None,
    )
    .unwrap();
    assert_eq!(parsed_c[0].para_idx, Some(1));

    let bm_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:bookmarkStart w:id=" 5 " w:name="BmPad"/><w:r><w:t>Text</w:t></w:r><w:bookmarkEnd w:id=" 5 "/></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let del_bm = delete_bookmark(bm_doc, None, Some("5")).unwrap();
    assert_eq!(del_bm.removed_starts, 1);
    assert_eq!(del_bm.removed_ends, 1);
}
