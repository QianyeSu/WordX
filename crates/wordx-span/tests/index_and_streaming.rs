use wordx_span::{
    DocumentIndex, DocumentStats, scan_paragraphs_streaming, search_paragraphs_streaming,
};

fn encode_utf16le_bom(s: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn encode_utf16be_bom(s: &str) -> Vec<u8> {
    let mut out = vec![0xFE, 0xFF];
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_be_bytes());
    }
    out
}

#[test]
fn nested_runs_in_textbox_and_ruby_preserve_outer_run_state() {
    let doc = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"><w:fldData>T1VURVI=</w:fldData></w:fldChar>"#,
        r#"<w:drawing><wp:inline><wp:docPr id="1" name="B1"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/><w:instrText> NUMPAGES </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>BoxField</w:t><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r>"#,
        r#"<w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:drawing><wp:inline><wp:docPr id="2" name="B2"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>BoxTwo</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing><w:tab/><w:t>Outer</w:t></w:r>"#,
        r#"<w:r><w:t>7</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"<w:p><w:r><w:ruby><w:rt><w:r><w:t>kan</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>han</w:t></w:r></w:rubyBase></w:ruby><w:tab/><w:t>AfterRuby</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.fields.len(), 2);
    assert!(idx.fields[0].balanced);
    assert_eq!(idx.fields[0].fld_data.as_deref(), Some("T1VURVI="));
    assert_eq!(idx.fields[0].instr_text, " PAGE ");
    assert_eq!(idx.fields[0].display_text, "\tOuter7");
    assert!(idx.fields[1].balanced);
    assert_eq!(idx.fields[1].instr_text, " NUMPAGES ");
    assert_eq!(idx.fields[1].display_text, "BoxField");
    assert_eq!(idx.paragraphs[0].final_text, "\tOuter7");
    assert_eq!(idx.paragraphs[1].final_text, "BoxField");
    assert_eq!(idx.paragraphs[2].final_text, "BoxTwo");
    assert_eq!(idx.paragraphs[3].final_text, "kanhan\tAfterRuby");
}

#[test]
fn single_run_fldchar_combinations_and_flddata_parse_accurately() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"><w:fldData xml:space="preserve">  SGVsbG8=  </w:fldData></w:fldChar><w:instrText xml:space="preserve"> ADDIN EN.CITE </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/><w:t>Cached</w:t></w:r>"#,
        r#"<w:r><w:t>Tail</w:t><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText> PAGE </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>42</w:t><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.fields.len(), 2);

    assert!(idx.fields[0].balanced);
    assert_eq!(idx.fields[0].fld_data.as_deref(), Some("SGVsbG8="));
    assert_eq!(idx.fields[0].instr_text, " ADDIN EN.CITE ");
    assert_eq!(idx.fields[0].display_text, "CachedTail");

    assert!(idx.fields[1].balanced);
    assert_eq!(idx.fields[1].instr_text, " PAGE ");
    assert_eq!(idx.fields[1].display_text, "42");
    assert_eq!(
        idx.fields[1].begin_run_span,
        idx.fields[1].separate_run_span.unwrap()
    );
    assert_eq!(
        idx.fields[1].begin_run_span,
        idx.fields[1].end_run_span.unwrap()
    );
    assert_eq!(idx.paragraphs[0].final_text, "CachedTail");
    assert_eq!(idx.paragraphs[1].final_text, "42");
}

#[test]
fn fields_isolate_textbox_text_nested_if_cached_text_and_deleted_instr_text() {
    let doc = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        // p0: nested IF field whose instruction contains a nested REF field with cached "1" and outer IF cached "A"
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> IF </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF x </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> = 1 "A" "B" </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>A</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        // p1: field display containing a drawing textbox; p2 is the textbox paragraph
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF box </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>Vis</w:t><w:drawing><wp:inline><wp:docPr id="2" name="TB"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>InsideBox</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        // p3: fldSimple containing a drawing textbox; p4 is the textbox paragraph
        r#"<w:p><w:fldSimple w:instr=" QUOTE "><w:r><w:t>SimpleVis</w:t><w:drawing><wp:inline><wp:docPr id="3" name="TB2"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>SimpleBox</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r></w:fldSimple></w:p>"#,
        // p5: deleted/moved instrText inside live field must not be collected
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> REF live </w:instrText></w:r>"#,
        r#"<w:del w:id="1" w:author="Ed"><w:r><w:instrText xml:space="preserve"> DELETED_INSTR </w:instrText></w:r></w:del>"#,
        r#"<w:moveFrom w:id="2" w:author="Ed"><w:r><w:instrText xml:space="preserve"> MOVED_INSTR </w:instrText></w:r></w:moveFrom>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Ok</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        // p6: entire field inside <w:del> preserves its own instrText (for citation hazard audit) while rejecting deeper nested <w:del>
        r#"<w:p><w:del w:id="3" w:author="Ed">"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM </w:instrText></w:r>"#,
        r#"<w:del w:id="4" w:author="Ed"><w:r><w:instrText xml:space="preserve"> NESTED_DEL </w:instrText></w:r></w:del>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:delText>Old</w:delText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:del></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.paragraphs[0].plain_text, "A");
    assert_eq!(idx.paragraphs[0].final_text, "A");
    assert_eq!(idx.paragraphs[0].original_text, "A");
    assert_eq!(idx.fields[0].display_text, "A");
    assert_eq!(idx.fields[1].display_text, "1");

    assert_eq!(idx.fields[2].display_text, "Vis");
    assert_eq!(idx.paragraphs[1].final_text, "Vis");
    assert_eq!(idx.paragraphs[2].final_text, "InsideBox");

    assert_eq!(idx.fields[3].display_text, "SimpleVis");
    assert_eq!(idx.paragraphs[3].final_text, "SimpleVis");
    assert_eq!(idx.paragraphs[4].final_text, "SimpleBox");

    assert_eq!(idx.fields[4].instr_text, " REF live ");
    assert_eq!(idx.fields[5].instr_text, " ADDIN ZOTERO_ITEM ");
    assert!(idx.fields[5].in_revision);

    let mut streamed = Vec::new();
    scan_paragraphs_streaming(doc.as_bytes(), |p| {
        streamed.push((
            p.index,
            p.final_text.to_string(),
            p.original_text.to_string(),
        ));
        Ok(())
    })
    .unwrap();
    assert_eq!(streamed.len(), idx.paragraphs.len());
    for (sp, dp) in streamed.iter().zip(idx.paragraphs.iter()) {
        assert_eq!(sp.0, dp.index);
        assert_eq!(sp.1, dp.final_text);
        assert_eq!(sp.2, dp.original_text);
    }
}

#[test]
fn case_insensitive_sdt_tag_scoped_to_sdt_pr_and_entity_decoded_attrs() {
    let doc = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
        r#"xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" "#,
        r#"mc:Ignorable="w14&#x20;w15"><w:body>"#,
        // Lowercase zotero_citation inside sdtPr -> MUST match
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="zotero_citation"/></w:sdtPr><w:sdtContent><w:r><w:t>[1]</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        // Entity-encoded tag inside paired <w:tag></w:tag> -> MUST match
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="mendeley&#x5F;cite"></w:tag></w:sdtPr><w:sdtContent><w:r><w:t>[2]</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        // Tag outside sdtPr (inside sdtContent) -> MUST NOT match
        r#"<w:p><w:sdt><w:sdtPr/><w:sdtContent><w:tag w:val="ZOTERO_FAKE"/><w:r><w:t>plain</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        // Entity-encoded vanish off/false, author, pStyle, fldCharType
        r#"<w:p><w:pPr><w:pStyle w:val="Body&amp;Text"/></w:pPr>"#,
        r#"<w:ins w:id="5" w:author="Alice &amp; Bob"><w:r><w:rPr><w:vanish w:val="&#x30;"/><w:webHidden w:val="&#x66;alse"/></w:rPr><w:t>Visible</w:t></w:r></w:ins>"#,
        r#"<w:r><w:fldChar w:fldCharType="&#x62;egin"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="&#x73;eparate"/></w:r><w:r><w:t>9</w:t></w:r><w:r><w:fldChar w:fldCharType="&#x65;nd"/></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert!(idx.ignorable_ok);
    assert_eq!(idx.mc_ignorable, vec!["w14", "w15"]);
    assert_eq!(idx.sdt_citation_spans.len(), 2);
    assert!(idx.paragraphs[0].has_citations);
    assert!(idx.paragraphs[1].has_citations);
    assert!(!idx.paragraphs[2].has_citations);
    assert!(!idx.paragraphs[3].has_hidden_text);
    assert_eq!(idx.paragraphs[3].style.as_deref(), Some("Body&Text"));
    assert_eq!(idx.revision_stats.authors, vec!["Alice & Bob"]);
    assert_eq!(idx.fields.len(), 1);
    assert!(idx.fields[0].balanced);

    let stats = DocumentStats::scan_streaming(doc.as_bytes()).unwrap();
    assert!(stats.ignorable_ok);
    assert_eq!(stats.mc_ignorable_count, 2);
    assert_eq!(stats.revision_authors, vec!["Alice & Bob"]);
    assert_eq!(stats.fields, 1);

    let mut streamed = Vec::new();
    scan_paragraphs_streaming(doc.as_bytes(), |p| {
        streamed.push((
            p.index,
            p.style.map(str::to_string),
            p.has_citations,
            p.final_text.to_string(),
        ));
        Ok(())
    })
    .unwrap();
    assert_eq!(streamed[0].2, true);
    assert_eq!(streamed[1].2, true);
    assert_eq!(streamed[2].2, false);
    assert_eq!(streamed[3].1.as_deref(), Some("Body&Text"));
}

#[test]
fn cdata_self_closing_roots_paired_empty_symmetry_and_style_separator_vanish() {
    // 1. Self-closing root part and self-closing <w:body/>
    let empty_root = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"/>"#;
    let empty_idx = DocumentIndex::parse(empty_root).unwrap();
    let empty_stats = DocumentStats::scan_streaming(empty_root.as_bytes()).unwrap();
    assert_eq!(empty_idx.namespaces.len(), 2);
    assert_eq!(empty_idx.mc_ignorable, vec!["w14"]);
    assert!(!empty_idx.ignorable_ok);
    assert_eq!(empty_idx.missing_ignorable_prefixes, vec!["w14"]);
    assert_eq!(empty_idx.root_open_tag_span.start, 0);
    assert_eq!(empty_idx.root_open_tag_span.end, empty_root.len());
    assert_eq!(empty_stats.namespaces_count, empty_idx.namespaces.len());
    assert_eq!(empty_stats.mc_ignorable_count, empty_idx.mc_ignorable.len());
    assert_eq!(empty_stats.ignorable_ok, empty_idx.ignorable_ok);

    let empty_body = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>"#;
    let body_idx = DocumentIndex::parse(empty_body).unwrap();
    let body_stats = DocumentStats::scan_streaming(empty_body.as_bytes()).unwrap();
    assert!(body_idx.paragraphs.is_empty());
    assert_eq!(body_stats.paragraphs, 0);

    // 2. CData, self-closing body/p/tbl/drawing/omath, paired br/pStyle/commentReference, and style separator vanish
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        // p0: style separator (<w:pPr><w:rPr><w:vanish/></w:rPr></w:pPr>) is NOT hidden run text; CData in w:t, w:delText, m:t, paired <w:br></w:br>, paired <w:pStyle></w:pStyle>
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"></w:pStyle><w:rPr><w:vanish/></w:rPr></w:pPr><w:r><w:t><![CDATA[X]]></w:t><w:br></w:br><w:t>Y</w:t></w:r><w:del w:id="1" w:author="A"><w:r><w:delText><![CDATA[Z]]></w:delText><w:br></w:br></w:r></w:del><m:oMath><m:r><m:t><![CDATA[a/b]]></m:t></m:r></m:oMath></w:p>"#,
        // p1: actual hidden run text
        r#"<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>Secret</w:t></w:r></w:p>"#,
        // p2: self-closing p, drawing, oMath, paired commentReference, empty del
        r#"<w:p/><w:p><w:r><w:drawing/><m:oMath/><w:commentReference w:id="7"></w:commentReference></w:r><w:del w:id="2" w:author="B"/><w:fldSimple w:instr=" PAGE "><w:r><w:t>3</w:t></w:r></w:fldSimple></w:p>"#,
        r#"<w:tbl/>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    let stats = DocumentStats::scan_streaming(doc.as_bytes()).unwrap();

    assert!(!idx.paragraphs[0].has_hidden_text);
    assert_eq!(idx.paragraphs[0].style.as_deref(), Some("Heading1"));
    assert_eq!(idx.paragraphs[0].final_text, "X Y");
    assert_eq!(idx.paragraphs[0].original_text, "X YZ\n");
    assert!(idx.math_spans[0].contains_slash_text);

    assert!(idx.paragraphs[1].has_hidden_text);

    assert_eq!(idx.paragraphs[2].final_text, "");
    assert!(idx.paragraphs[3].has_drawings);
    assert!(idx.paragraphs[3].has_math);
    assert!(idx.paragraphs[3].has_comments);
    assert!(idx.paragraphs[3].has_revisions);

    assert_eq!(stats.paragraphs, idx.paragraphs.len());
    assert_eq!(stats.tables, idx.tables.len());
    assert_eq!(stats.drawings, idx.drawing_count);
    assert_eq!(stats.math_blocks, idx.math_spans.len());
    assert_eq!(stats.comment_refs, idx.comment_refs.len());
    assert_eq!(stats.del_count, idx.revision_stats.del_count);
    assert_eq!(stats.fields, idx.fields.len());
    assert_eq!(stats.simple_fields, idx.simple_fields_count);

    let mut streamed = Vec::new();
    scan_paragraphs_streaming(doc.as_bytes(), |p| {
        streamed.push((
            p.index,
            p.style.map(str::to_string),
            p.final_text.to_string(),
            p.original_text.to_string(),
            p.has_math,
            p.has_drawings,
            p.has_citations,
        ));
        Ok(())
    })
    .unwrap();
    assert_eq!(streamed.len(), idx.paragraphs.len());
    for (sp, dp) in streamed.iter().zip(idx.paragraphs.iter()) {
        assert_eq!(sp.0, dp.index);
        assert_eq!(sp.1, dp.style);
        assert_eq!(sp.2, dp.final_text);
        assert_eq!(sp.3, dp.original_text);
        assert_eq!(sp.4, dp.has_math);
        assert_eq!(sp.5, dp.has_drawings);
        assert_eq!(sp.6, dp.has_citations);
    }
}

#[test]
fn streaming_handles_utf16_boms_and_emits_textbox_paragraphs_in_document_order() {
    let doc = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        r#"<w:p><w:r><w:t>HostBefore </w:t><w:drawing><wp:inline><wp:docPr id="1" name="Box"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>InnerOne</w:t></w:r></w:p><w:p><w:r><w:t>InnerTwo</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing><w:t>HostAfter</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Trailing</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    let mut streamed_order = Vec::new();
    scan_paragraphs_streaming(doc.as_bytes(), |p| {
        streamed_order.push((p.index, p.final_text.to_string()));
        Ok(())
    })
    .unwrap();
    assert_eq!(
        streamed_order,
        vec![
            (0, "HostBefore HostAfter".to_string()),
            (1, "InnerOne".to_string()),
            (2, "InnerTwo".to_string()),
            (3, "Trailing".to_string()),
        ]
    );
    for (sp, dp) in streamed_order.iter().zip(idx.paragraphs.iter()) {
        assert_eq!(sp.0, dp.index);
        assert_eq!(sp.1, dp.final_text);
    }

    for encoded in [encode_utf16le_bom(doc), encode_utf16be_bom(doc)] {
        let stats = DocumentStats::scan_streaming(&encoded).unwrap();
        assert_eq!(stats.paragraphs, idx.paragraphs.len());
        assert_eq!(stats.drawings, idx.drawing_count);
        assert!(stats.ignorable_ok);

        let hits = search_paragraphs_streaming(&encoded, "InnerTwo", true).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].para_idx, 2);
        assert_eq!(hits[0].text, "InnerTwo");
    }
}

#[test]
fn fld_data_after_end_or_on_non_begin_fldchar_in_single_run_is_ignored() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // Field 0: valid fldData on begin must NOT be overwritten by fldData inside end or after end
        r#"<w:p><w:r>"#,
        r#"<w:fldChar w:fldCharType="begin"><w:fldData>VALID</w:fldData></w:fldChar>"#,
        r#"<w:instrText> PAGE </w:instrText>"#,
        r#"<w:fldChar w:fldCharType="separate"/>"#,
        r#"<w:t>1</w:t>"#,
        r#"<w:fldChar w:fldCharType="end"><w:fldData>BOGUS_END</w:fldData></w:fldChar>"#,
        r#"<w:fldData>STRAY_AFTER</w:fldData>"#,
        r#"</w:r></w:p>"#,
        // Field 1: begin without fldData followed by stray fldData after end must stay None
        r#"<w:p><w:r>"#,
        r#"<w:fldChar w:fldCharType="begin"/>"#,
        r#"<w:instrText> NUMPAGES </w:instrText>"#,
        r#"<w:fldChar w:fldCharType="separate"/>"#,
        r#"<w:t>9</w:t>"#,
        r#"<w:fldChar w:fldCharType="end"/>"#,
        r#"<w:fldData>SHOULD_NOT_ATTACH</w:fldData>"#,
        r#"</w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.fields.len(), 2);
    assert_eq!(idx.fields[0].fld_data.as_deref(), Some("VALID"));
    assert_eq!(idx.fields[0].display_text, "1");
    assert_eq!(idx.fields[1].fld_data, None);
    assert_eq!(idx.fields[1].display_text, "9");
}

#[test]
fn multi_para_fields_spanning_del_and_nested_txbx_inside_fldsimple_inside_fldchar_match_streaming()
{
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-16"?>"#,
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
        r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
        r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        // Multi-paragraph complex field spanning <w:del> in instruction and display
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> INCLUDETEXT </w:instrText></w:r></w:p>"#,
        r#"<w:p><w:del w:id="1" w:author="Ed"><w:r><w:instrText xml:space="preserve"> DEL_INSTR </w:instrText></w:r></w:del><w:r><w:instrText xml:space="preserve">LIVE</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:del w:id="2" w:author="Ed"><w:r><w:delText>Old</w:delText></w:r></w:del><w:ins w:id="3" w:author="Ed"><w:r><w:t>New</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:r><w:t>Tail</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // Deeply nested <w:txbxContent> inside <w:fldSimple> inside <w:fldChar>
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> OUTER </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:fldSimple w:instr=" INNER "><w:r><w:t>VisSimple</w:t><w:drawing><wp:inline><wp:docPr id="4" name="Deep"/><wps:wsp><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>Deep实验</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing><w:t>EndSimple</w:t></w:r></w:fldSimple>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.fields.len(), 3);
    // Multi-para field
    assert_eq!(idx.fields[0].para_idx, Some(0));
    assert_eq!(idx.fields[0].end_para_idx, Some(2));
    assert_eq!(idx.fields[0].instr_text, " INCLUDETEXT LIVE");
    assert_eq!(idx.fields[0].display_text, "NewTail");
    assert!(!idx.fields[0].in_revision);

    // Outer complex field and inner fldSimple must not swallow Deep实验 from nested textbox
    assert_eq!(idx.fields[1].display_text, "VisSimpleEndSimple");
    assert_eq!(idx.fields[2].display_text, "VisSimpleEndSimple");
    assert_eq!(idx.paragraphs[3].final_text, "VisSimpleEndSimple");
    assert_eq!(idx.paragraphs[4].final_text, "Deep实验");

    for bytes in [
        doc.as_bytes().to_vec(),
        encode_utf16le_bom(doc),
        encode_utf16be_bom(doc),
    ] {
        let stats = DocumentStats::scan_streaming(&bytes).unwrap();
        assert_eq!(stats.paragraphs, idx.paragraphs.len());
        assert_eq!(stats.fields, idx.fields.len());
        assert_eq!(stats.simple_fields, idx.simple_fields_count);

        let mut streamed = Vec::new();
        scan_paragraphs_streaming(&bytes, |p| {
            streamed.push((
                p.index,
                p.final_text.to_string(),
                p.original_text.to_string(),
                p.has_citations,
                p.has_drawings,
            ));
            Ok(())
        })
        .unwrap();
        assert_eq!(streamed.len(), idx.paragraphs.len());
        for (sp, dp) in streamed.iter().zip(idx.paragraphs.iter()) {
            assert_eq!(sp.0, dp.index);
            assert_eq!(sp.1, dp.final_text);
            assert_eq!(sp.2, dp.original_text);
            assert_eq!(sp.3, dp.has_citations);
            assert_eq!(sp.4, dp.has_drawings);
        }
    }
}

#[test]
fn bookmark_pairing_handles_nesting_duplicate_ids_lifo_unmatched_and_unclosed() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p>"#,
        // Stray unmatched bookmarkEnd before any bookmarkStart -> must be a no-op
        r#"<w:bookmarkEnd w:id="999"/>"#,
        // Outer bookmark (paired start/end tags)
        r#"<w:bookmarkStart w:id="1" w:name="outer"></w:bookmarkStart>"#,
        // Nested bookmark (empty-element tags)
        r#"<w:bookmarkStart w:id="2" w:name="inner"/>"#,
        r#"<w:r><w:t>Hello</w:t></w:r>"#,
        r#"<w:bookmarkEnd w:id="2"/>"#,
        // Duplicate bookmark IDs ("dup") opened twice; first end must close the inner one (LIFO)
        r#"<w:bookmarkStart w:id="dup" w:name="dup_first"/>"#,
        r#"<w:bookmarkStart w:id="dup" w:name="dup_second"/>"#,
        r#"<w:r><w:t>World</w:t></w:r>"#,
        r#"<w:bookmarkEnd w:id="dup"/>"#,
        r#"<w:r><w:t>AfterInnerDup</w:t></w:r>"#,
        r#"<w:bookmarkEnd w:id="dup"></w:bookmarkEnd>"#,
        // Extra unmatched bookmarkEnd for already-closed "dup" -> must be a no-op
        r#"<w:bookmarkEnd w:id="dup"/>"#,
        // Unclosed bookmarkStart -> end_span stays None
        r#"<w:bookmarkStart w:id="3" w:name="unclosed"/>"#,
        r#"<w:bookmarkEnd w:id="1"/>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.bookmarks.len(), 5);

    // 0: outer (id="1")
    assert_eq!(idx.bookmarks[0].id, "1");
    assert_eq!(idx.bookmarks[0].name, "outer");
    assert_eq!(idx.bookmarks[0].para_idx, Some(0));
    assert_eq!(
        idx.bookmarks[0].start_span.slice(doc),
        r#"<w:bookmarkStart w:id="1" w:name="outer">"#
    );
    assert_eq!(
        idx.bookmarks[0].end_span.unwrap().slice(doc),
        r#"<w:bookmarkEnd w:id="1"/>"#
    );

    // 1: inner (id="2")
    assert_eq!(idx.bookmarks[1].id, "2");
    assert_eq!(idx.bookmarks[1].name, "inner");
    assert_eq!(
        idx.bookmarks[1].start_span.slice(doc),
        r#"<w:bookmarkStart w:id="2" w:name="inner"/>"#
    );
    assert_eq!(
        idx.bookmarks[1].end_span.unwrap().slice(doc),
        r#"<w:bookmarkEnd w:id="2"/>"#
    );

    // 2 & 3: duplicate ID "dup" paired in LIFO order
    assert_eq!(idx.bookmarks[2].id, "dup");
    assert_eq!(idx.bookmarks[2].name, "dup_first");
    assert_eq!(idx.bookmarks[3].id, "dup");
    assert_eq!(idx.bookmarks[3].name, "dup_second");
    let dup_first_end = idx.bookmarks[2].end_span.unwrap();
    let dup_second_end = idx.bookmarks[3].end_span.unwrap();
    // Inner ("dup_second") closes at the earlier self-closing <w:bookmarkEnd w:id="dup"/>
    assert_eq!(dup_second_end.slice(doc), r#"<w:bookmarkEnd w:id="dup"/>"#);
    // Outer ("dup_first") closes at the later paired <w:bookmarkEnd w:id="dup">
    assert_eq!(dup_first_end.slice(doc), r#"<w:bookmarkEnd w:id="dup">"#);
    assert!(dup_second_end.end < dup_first_end.start);

    // 4: unclosed (id="3")
    assert_eq!(idx.bookmarks[4].id, "3");
    assert_eq!(idx.bookmarks[4].name, "unclosed");
    assert!(idx.bookmarks[4].end_span.is_none());
}

#[test]
fn single_run_and_multi_run_complex_fields_preserve_exact_run_spans() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // Multi-run complex field followed by single-run complex field followed by another multi-run field
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText> REF first </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>One</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText> PAGE </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>2</w:t><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText> REF third </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>Three</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    assert_eq!(idx.fields.len(), 3);

    // Multi-run field 0
    let f0 = &idx.fields[0];
    assert!(f0.balanced);
    assert_eq!(
        f0.begin_run_span.slice(doc),
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#
    );
    assert_eq!(
        f0.separate_run_span.unwrap().slice(doc),
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#
    );
    assert_eq!(
        f0.end_run_span.unwrap().slice(doc),
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
    );
    assert_eq!(f0.full_span.start, f0.begin_run_span.start);
    assert_eq!(f0.full_span.end, f0.end_run_span.unwrap().end);
    assert_eq!(f0.instr_text, " REF first ");
    assert_eq!(f0.display_text, "One");

    // Single-run field 1 (moves to self.fields before </w:r> triggers finalize_run_spans)
    let f1 = &idx.fields[1];
    assert!(f1.balanced);
    let expected_single_run = r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText> PAGE </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>2</w:t><w:fldChar w:fldCharType="end"/></w:r>"#;
    assert_eq!(f1.begin_run_span.slice(doc), expected_single_run);
    assert_eq!(
        f1.separate_run_span.unwrap().slice(doc),
        expected_single_run
    );
    assert_eq!(f1.end_run_span.unwrap().slice(doc), expected_single_run);
    assert_eq!(f1.full_span, f1.begin_run_span);
    assert_eq!(f1.instr_text, " PAGE ");
    assert_eq!(f1.display_text, "2");

    // Multi-run field 2 (closed after completed fields already exist in self.fields)
    let f2 = &idx.fields[2];
    assert!(f2.balanced);
    assert_eq!(
        f2.begin_run_span.slice(doc),
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#
    );
    assert_eq!(
        f2.separate_run_span.unwrap().slice(doc),
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#
    );
    assert_eq!(
        f2.end_run_span.unwrap().slice(doc),
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
    );
    assert_eq!(f2.full_span.start, f2.begin_run_span.start);
    assert_eq!(f2.full_span.end, f2.end_run_span.unwrap().end);
    assert_eq!(f2.instr_text, " REF third ");
    assert_eq!(f2.display_text, "Three");
}
