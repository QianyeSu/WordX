use serde_json::json;
use wordx_cite::detect::extract_zotero_json_slice;
use wordx_cite::{
    BibEntry, CitationAuditOptions, CitationKind, SuperscriptIssueKind, ZoteroLiveBuilder,
    audit_citations_in_parts_with_options, detect_citations, extract_zotero_metadata,
    scan_superscript_findings_in_part, validate_citations,
};
use wordx_span::DocumentIndex;

#[test]
fn scan_superscript_ignores_mendeley_sdt_rpr_change_and_move_from_and_decodes_entities_and_nested_runs()
 {
    let doc = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        // p0: prose start with Mendeley v3 SDT superscript citation -> must NOT be NakedCitation
        r#"<w:p><w:r><w:t>Recent work confirms this trend</w:t></w:r>"#,
        r#"<w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_abc"/></w:sdtPr>"#,
        r#"<w:sdtContent><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r></w:sdtContent></w:sdt>"#,
        r#"<w:r><w:t>.</w:t></w:r></w:p>"#,
        // p1: <w:rPrChange> containing old superscript and <w:moveFrom> superscript -> must NOT be flagged
        r#"<w:p><w:r><w:t>Historical formatting</w:t></w:r>"#,
        r#"<w:r><w:rPr><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange></w:rPr><w:t>12</w:t></w:r>"#,
        r#"<w:moveFrom w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>13</w:t></w:r></w:moveFrom>"#,
        r#"<w:t>.</w:t></w:p>"#,
        // p2: entity-encoded attribute w:val="&#x73;uperscript" -> MUST be flagged as NakedCitation "14"
        r#"<w:p><w:r><w:t>Entity attribute</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="&#x73;uperscript"/></w:rPr><w:t>14</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
        // p3 (outer) + p4 (textbox inner): nested <w:r> inside <w:txbxContent>
        // Outer superscript run carries <w:drawing> with non-superscript textbox run "Box" and outer <w:t>15</w:t>.
        r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr>"#,
        r#"<w:drawing><wp:inline><wp:docPr id="1" name="B1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>Box</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing>"#,
        r#"<w:t>15</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
        // p5: nested <w:r> inside <w:ruby> within superscript outer <w:r>
        r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr>"#,
        r#"<w:ruby><w:rt><w:r><w:t>rt</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>base</w:t></w:r></w:rubyBase></w:ruby>"#,
        r#"<w:t>16</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    let findings = scan_superscript_findings_in_part("word/document.xml", doc, &idx);
    let naked: Vec<(Option<usize>, &str)> = findings
        .iter()
        .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
        .map(|f| (f.para_idx, f.text.as_str()))
        .collect();
    assert_eq!(
        naked,
        vec![(Some(2), "14"), (Some(3), "15"), (Some(5), "16")],
        "{findings:?}"
    );
}

#[test]
fn detect_zotero_multispace_tab_sdt_exclusions_and_innermost_textbox_para() {
    let doc = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        // p0: split Zotero field
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM </w:instrText></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> CSL_CITATION {"citationID":"C1","citationItems":[{"id":1,"uris":["http://zotero.org/users/1/items/KEY1"]}]} </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>1</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        // p1 (outer) -> p2 (innermost textbox paragraph) with Mendeley SDT
        r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="B1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_box"/></w:sdtPr><w:sdtContent>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:r><w:t>2</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>FB</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
        r#"<w:del w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>DEL</w:t></w:r></w:del>"#,
        r#"<w:moveFrom w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>MOV</w:t></w:r></w:moveFrom>"#,
        r#"</w:sdtContent></w:sdt></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    assert!(
        extract_zotero_json_slice("ADDIN ZOTERO_ITEM  \t CSL_CITATION\t{\"a\":1}")
            .is_some_and(|s| s == "{\"a\":1}")
    );
    let (cid, keys) = extract_zotero_metadata(
        "ADDIN ZOTERO_ITEM   CSL_CITATION {\"citationID\":\"C1\",\"citationItems\":[{\"uris\":[\"http://zotero.org/users/1/items/KEY1\"]}]}",
    );
    assert_eq!(cid.as_deref(), Some("C1"));
    assert_eq!(keys, vec!["KEY1"]);

    let idx = DocumentIndex::parse(doc).unwrap();
    let val = validate_citations(doc, &idx);
    assert!(
        val.is_ok(),
        "unexpected validation errors: {:?}",
        val.errors
    );

    let detected = detect_citations(doc, &idx);
    assert_eq!(detected.len(), 2);
    assert_eq!(detected[0].kind, CitationKind::ZoteroItem);
    assert_eq!(detected[0].citation_id.as_deref(), Some("C1"));
    assert_eq!(detected[0].item_keys, vec!["KEY1"]);

    assert_eq!(detected[1].kind, CitationKind::MendeleySdt);
    assert_eq!(detected[1].display_text, "2");
    assert_eq!(detected[1].para_idx, Some(2));
}

#[test]
fn classify_instr_multispace_addin_zotero_item_and_rejects_unknown_suffix() {
    assert_eq!(
        extract_zotero_json_slice(r#"ADDIN ZOTERO_ITEM_FOO {"a":1}"#),
        None
    );
    assert_eq!(
        extract_zotero_json_slice(r#"ADDIN ZOTERO_ITEM2 {"a":1}"#),
        None
    );

    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> ADDIN </w:instrText></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> ZOTERO_ITEM   CSL_CITATION {"citationID":"C2","citationItems":[{"id":1,"uris":["http://zotero.org/users/1/items/KEY2"]}]} </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>1</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let val = validate_citations(doc, &idx);
    assert!(
        val.is_ok(),
        "unexpected validation errors: {:?}",
        val.errors
    );
    assert_eq!(val.zotero_items, 1);

    let detected = detect_citations(doc, &idx);
    assert_eq!(detected.len(), 1);
    assert_eq!(detected[0].kind, CitationKind::ZoteroItem);
    assert_eq!(detected[0].citation_id.as_deref(), Some("C2"));
    assert_eq!(detected[0].item_keys, vec!["KEY2"]);
}

#[test]
fn scan_superscript_isolates_fld_simple_across_txbx_content() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        // p0 wraps <w:fldSimple> containing a drawing/textbox (p1) with naked superscript "17"
        // plus a Mendeley SDT superscript "2" (ignored), while outer <w:fldSimple> run "1" must remain ignored.
        r#"<w:p><w:fldSimple w:instr=" REF _Ref1 ">"#,
        r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr>"#,
        r#"<w:drawing><wp:inline><wp:docPr id="1" name="B1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>Claim</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>17</w:t></w:r>"#,
        r#"<w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_inner"/></w:sdtPr><w:sdtContent><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r></w:sdtContent></w:sdt>"#,
        r#"<w:r><w:t>.</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing>"#,
        r#"<w:t>1</w:t></w:r>"#,
        r#"</w:fldSimple></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    let findings = scan_superscript_findings_in_part("word/document.xml", doc, &idx);
    let naked: Vec<(Option<usize>, &str)> = findings
        .iter()
        .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
        .map(|f| (f.para_idx, f.text.as_str()))
        .collect();
    assert_eq!(naked, vec![(Some(1), "17")], "{findings:?}");
}

#[test]
fn audit_preserves_footnote_plain_numeric_location_and_detects_move_sdt_hazards() {
    let entry = BibEntry {
        key: "K1".to_string(),
        uri: "http://zotero.org/users/1/items/K1".to_string(),
        title: "First Paper".to_string(),
        first_author: "Alpha".to_string(),
        year: "2020".to_string(),
        csl_json: json!({"id": 1, "type": "article-journal", "title": "First Paper"}),
    };
    let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[entry], "1", true).unwrap();

    let doc = format!(
        concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Body text</w:t></w:r>{f1}<w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"<w:p><w:moveTo w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_m1"/></w:sdtPr><w:sdtContent><w:r><w:t>(Moved)</w:t></w:r></w:sdtContent></w:sdt></w:moveTo></w:p>"#,
            r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[1] Alpha A. (2020). First Paper.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        ),
        f1 = f1,
    );
    let footnotes = concat!(
        r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:footnote w:id="1"><w:p><w:r><w:t>First note.</w:t></w:r></w:p><w:p><w:r><w:t>See claim</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>9</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p></w:footnote>"#,
        r#"</w:footnotes>"#,
    );

    let rep = audit_citations_in_parts_with_options(
        &[
            ("word/document.xml", &doc),
            ("word/footnotes.xml", footnotes),
        ],
        None,
        None,
        None,
        CitationAuditOptions::default(),
    )
    .unwrap();

    let missing_9 = rep
        .findings
        .iter()
        .find(|f| f.code == "REFERENCES_MISSING_CITED" && f.current_value.as_deref() == Some("[9]"))
        .expect("expected missing numeric finding for [9]");
    assert_eq!(missing_9.part, "word/footnotes.xml");
    assert_eq!(missing_9.para_idx, Some(1));

    assert!(
        rep.track_changes_hazards
            .iter()
            .any(|h| h.kind == CitationKind::MendeleySdt && h.para_idx == Some(1)),
        "expected MendeleySdt hazard for <w:moveTo>, got: {:?}",
        rep.track_changes_hazards
    );
}
