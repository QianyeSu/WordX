use wordx_span::{
    BarrierKind, ByteSpan, DocumentIndex, SpanError, extract_editable_clusters,
    extract_editable_clusters_with_context, extract_editable_clusters_with_opts,
    extract_protected_barriers_with_context, extract_protected_barriers_with_opts,
};

fn wrap_doc(body_inner: &str) -> String {
    format!(
        concat!(
            r#"<w:document"#,
            r#" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#,
            r#" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#,
            r#" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
            r#" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>{body_inner}</w:body></w:document>"#
        ),
        body_inner = body_inner
    )
}

#[test]
fn ins_wrapper_does_not_leak_into_containers() {
    let containers = [
        (
            "hyperlink",
            r#"<w:hyperlink r:id="rId1"><w:r><w:t>link</w:t></w:r></w:hyperlink>"#,
            false,
            "link",
        ),
        (
            "sdt",
            r#"<w:sdt><w:sdtPr><w:tag w:val="Field"/></w:sdtPr><w:sdtContent><w:r><w:t>sdtval</w:t></w:r></w:sdtContent></w:sdt>"#,
            true,
            "sdtval",
        ),
        (
            "moveTo",
            r#"<w:moveTo w:id="2" w:author="B"><w:r><w:t>moved</w:t></w:r></w:moveTo>"#,
            false,
            "moved",
        ),
        (
            "smartTag",
            r#"<w:smartTag w:element="date"><w:r><w:t>2026</w:t></w:r></w:smartTag>"#,
            false,
            "2026",
        ),
        (
            "customXml",
            r#"<w:customXml w:element="item"><w:r><w:t>cval</w:t></w:r></w:customXml>"#,
            false,
            "cval",
        ),
        (
            "alternateContent",
            r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>choice</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>fb</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
            false,
            "choice",
        ),
    ];

    for (name, inner, include_sdt, expected_text) in containers {
        let doc = wrap_doc(&format!(
            r#"<w:p><w:ins w:id="1" w:author="A"><w:r><w:t>pre</w:t></w:r>{inner}<w:r><w:t>post</w:t></w:r></w:ins></w:p>"#
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let clusters =
            extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, include_sdt).unwrap();
        let texts: Vec<&str> = clusters.iter().map(|c| c.combined_text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["pre", expected_text, "post"],
            "container {name} failed to isolate cluster"
        );
        assert!(
            clusters[0].ins_wrapper.is_some(),
            "leading run in <w:ins> before {name} should keep ins_wrapper"
        );
        assert!(
            clusters[1].ins_wrapper.is_none(),
            "cluster inside {name} must NOT inherit outer ins_wrapper"
        );
        assert!(
            clusters[1].runs[0].ins_wrapper.is_none(),
            "run inside {name} must NOT inherit outer ins_wrapper"
        );
        assert!(
            clusters[2].ins_wrapper.is_some(),
            "trailing run in <w:ins> after {name} should keep ins_wrapper"
        );
    }

    // Inner <w:ins> strictly inside a container still gets its own inner ins_wrapper.
    let nested_doc = wrap_doc(
        r#"<w:p><w:ins w:id="1" w:author="A"><w:hyperlink r:id="rId1"><w:ins w:id="2" w:author="B"><w:r><w:t>inner</w:t></w:r></w:ins></w:hyperlink></w:ins></w:p>"#,
    );
    let idx = DocumentIndex::parse(&nested_doc).unwrap();
    let clusters = extract_editable_clusters(&nested_doc, idx.paragraphs[0].span).unwrap();
    assert_eq!(clusters.len(), 1);
    let ins = clusters[0].ins_wrapper.as_ref().unwrap();
    assert_eq!(ins.open_tag, r#"<w:ins w:id="2" w:author="B">"#);
    assert_eq!(
        ins.ins_span.slice(&nested_doc),
        r#"<w:ins w:id="2" w:author="B"><w:r><w:t>inner</w:t></w:r></w:ins>"#
    );
}

#[test]
fn containers_bookmarks_footnote_ref_and_ptab_split_clusters_and_emit_barriers() {
    let doc = wrap_doc(concat!(
        r#"<w:p><w:r><w:t>A</w:t></w:r><w:moveTo w:id="2" w:author="B"><w:r><w:t>B</w:t></w:r></w:moveTo><w:r><w:t>C</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>A</w:t></w:r><mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>B</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>FB</w:t></w:r></mc:Fallback></mc:AlternateContent><w:r><w:t>C</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>A</w:t></w:r><w:bookmarkStart w:id="1" w:name="bm"/><w:r><w:t>B</w:t></w:r><w:bookmarkEnd w:id="1"/><w:r><w:t>C</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>A</w:t></w:r><w:smartTag w:element="x"><w:r><w:t>B</w:t></w:r></w:smartTag><w:customXml w:element="y"><w:r><w:t>C</w:t></w:r></w:customXml><w:r><w:t>D</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>A</w:t><w:ptab w:relativeTo="margin" w:alignment="right"/></w:r><w:r><w:t>B</w:t></w:r><w:r><w:t>C</w:t><w:footnoteReference w:id="1"/></w:r><w:r><w:t>D</w:t></w:r><w:footnoteReference w:id="2"></w:footnoteReference><w:r><w:t>E</w:t></w:r></w:p>"#,
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();

    // p0: moveTo
    let c0 = extract_editable_clusters(&doc, idx.paragraphs[0].span).unwrap();
    assert_eq!(
        c0.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["A", "B", "C"]
    );
    let b0 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_eq!(b0.len(), 2);
    assert!(b0.iter().all(|b| b.kind == BarrierKind::Other));

    // p1: AlternateContent
    let c1 = extract_editable_clusters(&doc, idx.paragraphs[1].span).unwrap();
    assert_eq!(
        c1.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["A", "B", "C"]
    );

    // p2: bookmarks
    let c2 = extract_editable_clusters(&doc, idx.paragraphs[2].span).unwrap();
    assert_eq!(
        c2.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["A", "B", "C"]
    );
    let b2 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[2].span, false).unwrap();
    assert_eq!(b2.len(), 2);
    assert!(b2.iter().all(|b| b.kind == BarrierKind::Other));

    // p3: smartTag + customXml
    let c3 = extract_editable_clusters(&doc, idx.paragraphs[3].span).unwrap();
    assert_eq!(
        c3.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["A", "B", "C", "D"]
    );
    let b3 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[3].span, false).unwrap();
    assert_eq!(b3.len(), 4);

    // p4: ptab + footnoteReference (mixed inside run and standalone Start/End)
    let c4 = extract_editable_clusters(&doc, idx.paragraphs[4].span).unwrap();
    assert_eq!(
        c4.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["B", "D", "E"]
    );
    let b4 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[4].span, false).unwrap();
    assert_eq!(b4.len(), 3);
    assert!(b4.iter().all(|b| b.kind == BarrierKind::Other));
}

#[test]
fn single_run_fld_char_and_shared_separate_end_preserve_visible_text_and_nested_ins_boundary() {
    let doc = wrap_doc(concat!(
        // p0: separate + <w:t>42</w:t> in same run
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/><w:t>42</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> tail</w:t></w:r></w:p>"#,
        // p1: <w:t>42</w:t> + end in same run
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>42</w:t><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> tail</w:t></w:r></w:p>"#,
        // p2: entire complex field in one single <w:r>
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/><w:instrText> PAGE </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>42</w:t><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> tail</w:t></w:r></w:p>"#,
        // p3: two fields in one <w:r>
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/><w:instrText> A </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>1</w:t><w:fldChar w:fldCharType="end"/><w:fldChar w:fldCharType="begin"/><w:instrText> B </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>2</w:t><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // p4: complex field ending inside nested <w:ins> must not leak outer ins_wrapper
        r#"<w:p><w:ins w:id="1" w:author="A"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:ins w:id="2" w:author="B"><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>42</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>inside</w:t></w:r></w:ins><w:r><w:t>outer</w:t></w:r></w:ins></w:p>"#,
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();

    for p_idx in 0..=2 {
        let b =
            extract_protected_barriers_with_opts(&doc, idx.paragraphs[p_idx].span, false).unwrap();
        assert_eq!(b.len(), 1, "p{p_idx} should have 1 field barrier");
        assert_eq!(b[0].kind, BarrierKind::Field);
        assert_eq!(b[0].visible_text, "42", "p{p_idx} lost visible_text");

        let c = extract_editable_clusters(&doc, idx.paragraphs[p_idx].span).unwrap();
        assert_eq!(
            c.iter()
                .map(|cl| cl.combined_text.as_str())
                .collect::<Vec<_>>(),
            vec![" tail"],
            "p{p_idx} failed editable cluster extraction after field"
        );
    }

    let b3 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[3].span, false).unwrap();
    assert_eq!(b3.len(), 2);
    assert!(b3[0].span.end <= b3[1].span.start);
    assert_eq!(b3[0].kind, BarrierKind::Field);
    assert_eq!(b3[0].visible_text, "1");
    assert_eq!(b3[1].kind, BarrierKind::Field);
    assert_eq!(b3[1].visible_text, "2");

    let c4 = extract_editable_clusters(&doc, idx.paragraphs[4].span).unwrap();
    assert_eq!(
        c4.iter()
            .map(|cl| cl.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["inside", "outer"]
    );
    assert!(
        c4[0].ins_wrapper.is_none(),
        "run inside nested <w:ins> opened inside field must not inherit outer ins_wrapper"
    );
    assert!(c4[1].ins_wrapper.is_some());
}

#[test]
fn cdata_is_extracted_and_invalid_entity_ref_errors() {
    let doc_cdata = wrap_doc(concat!(
        r#"<w:p><w:r><w:t><![CDATA[hello]]></w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText><![CDATA[ PAGE ]]></w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t><![CDATA[42]]></w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
    ));
    let idx = DocumentIndex::parse(&doc_cdata).unwrap();
    let c0 = extract_editable_clusters(&doc_cdata, idx.paragraphs[0].span).unwrap();
    assert_eq!(c0.len(), 1);
    assert_eq!(c0[0].combined_text, "hello");

    let b1 =
        extract_protected_barriers_with_opts(&doc_cdata, idx.paragraphs[1].span, false).unwrap();
    assert_eq!(b1.len(), 1);
    assert_eq!(b1[0].kind, BarrierKind::Field);
    assert_eq!(b1[0].visible_text, "42");

    let doc_bad_entity = wrap_doc(r#"<w:p><w:r><w:t>A&nbsp;B</w:t></w:r></w:p>"#);
    let p_start = doc_bad_entity.find("<w:p>").unwrap();
    let p_end = doc_bad_entity.find("</w:p>").unwrap() + "</w:p>".len();
    let bad_span = ByteSpan {
        start: p_start,
        end: p_end,
    };
    assert!(matches!(
        extract_editable_clusters(&doc_bad_entity, bad_span),
        Err(SpanError::XmlParse { .. })
    ));
    assert!(matches!(
        extract_protected_barriers_with_opts(&doc_bad_entity, bad_span, false),
        Err(SpanError::XmlParse { .. })
    ));
}

#[test]
fn non_char_boundary_para_span_returns_invalid_span_without_panicking() {
    let doc = wrap_doc(r#"<w:p><w:r><w:t>中文测试</w:t></w:r></w:p>"#);
    let zh_offset = doc.find('中').unwrap();
    assert!(!doc.is_char_boundary(zh_offset + 1));

    let bad_start = ByteSpan {
        start: zh_offset + 1,
        end: doc.len(),
    };
    assert!(matches!(
        extract_editable_clusters_with_opts(&doc, bad_start, false),
        Err(SpanError::InvalidSpan { .. })
    ));
    assert!(matches!(
        extract_protected_barriers_with_opts(&doc, bad_start, false),
        Err(SpanError::InvalidSpan { .. })
    ));

    let bad_end = ByteSpan {
        start: 0,
        end: zh_offset + 1,
    };
    assert!(matches!(
        extract_editable_clusters_with_opts(&doc, bad_end, false),
        Err(SpanError::InvalidSpan { .. })
    ));
    assert!(matches!(
        extract_protected_barriers_with_opts(&doc, bad_end, false),
        Err(SpanError::InvalidSpan { .. })
    ));
}

#[test]
fn nested_citation_sdt_and_crossing_field_sdt_boundaries_preserve_barriers() {
    let doc = wrap_doc(concat!(
        // p0: non-citation SDT wrapping a citation SDT when include_sdt = true
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="OuterBox"/></w:sdtPr><w:sdtContent><w:r><w:t>Lead </w:t></w:r><w:sdt><w:sdtPr><w:tag w:val="ZOTERO_CITATION"/></w:sdtPr><w:sdtContent><w:r><w:t>(Doe, 2021)</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> Tail</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        // p1: complex field starting outside SDT and ending inside SDT
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF </w:instrText></w:r><w:sdt><w:sdtPr><w:tag w:val="FieldBox"/></w:sdtPr><w:sdtContent><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig 3</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:sdtContent></w:sdt><w:r><w:t> ok</w:t></w:r></w:p>"#,
        // p2: SDT closing inside <w:ins> with include_sdt = true must not leak ins_wrapper
        r#"<w:p><w:ins w:id="1" w:author="A"><w:sdt><w:sdtPr><w:tag w:val="Inner"/></w:sdtPr><w:sdtContent><w:r><w:t>in_sdt</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t>after_sdt</w:t></w:r></w:ins></w:p>"#,
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();

    let c0 = extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_eq!(
        c0.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["Lead ", " Tail"]
    );
    let b0 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_eq!(b0.len(), 3);
    assert_eq!(b0[0].kind, BarrierKind::Other);
    assert_eq!(b0[1].kind, BarrierKind::Field);
    assert_eq!(b0[1].visible_text, "(Doe, 2021)");
    assert_eq!(b0[2].kind, BarrierKind::Other);

    for include_sdt in [false, true] {
        let b1 = extract_protected_barriers_with_opts(&doc, idx.paragraphs[1].span, include_sdt)
            .unwrap();
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0].kind, BarrierKind::Field);
        assert_eq!(b1[0].visible_text, "Fig 3");

        let c1 =
            extract_editable_clusters_with_opts(&doc, idx.paragraphs[1].span, include_sdt).unwrap();
        assert_eq!(
            c1.iter()
                .map(|c| c.combined_text.as_str())
                .collect::<Vec<_>>(),
            vec![" ok"]
        );
    }

    let c2 = extract_editable_clusters_with_opts(&doc, idx.paragraphs[2].span, true).unwrap();
    assert_eq!(
        c2.iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["in_sdt", "after_sdt"]
    );
    assert!(c2[0].ins_wrapper.is_none());
    assert!(c2[1].ins_wrapper.is_some());
}

fn assert_barriers_strict_and_disjoint(
    doc: &str,
    clusters: &[wordx_span::EditableCluster],
    barriers: &[wordx_span::ProtectedBarrier],
) {
    for pair in barriers.windows(2) {
        assert!(
            pair[0].span.end <= pair[1].span.start,
            "barriers out-of-order or overlapping: {:?} ({}) vs {:?} ({})",
            pair[0].span,
            pair[0].span.slice(doc),
            pair[1].span,
            pair[1].span.slice(doc),
        );
    }
    for c in clusters {
        for r in &c.runs {
            for b in barriers {
                assert!(
                    r.run_span.end <= b.span.start || b.span.end <= r.run_span.start,
                    "editable run {:?} ({}) overlaps barrier {:?} ({})",
                    r.run_span,
                    r.run_span.slice(doc),
                    b.span,
                    b.span.slice(doc),
                );
            }
        }
    }
}

#[test]
fn crossing_field_into_sdt_protects_trailing_runs_and_closes_editable_sdt() {
    let doc = wrap_doc(concat!(
        // p0: non-citation SDT with run after complex field ends inside SDT
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF </w:instrText></w:r><w:sdt><w:sdtPr><w:tag w:val="FieldBox"/></w:sdtPr><w:sdtContent><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig 3</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>AfterFieldInSdt</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> ok</w:t></w:r></w:p>"#,
        // p1: citation SDT with run after complex field ends inside SDT
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN ZOTERO </w:instrText></w:r><w:sdt><w:sdtPr><w:tag w:val="ZOTERO_CITATION"/></w:sdtPr><w:sdtContent><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Doe, 2021)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>TrailCit</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> ok</w:t></w:r></w:p>"#,
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();

    // p0 with include_sdt = false: AfterFieldInSdt is NOT editable and MUST be covered by barriers.
    let c0_false =
        extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_eq!(
        c0_false
            .iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec![" ok"]
    );
    let b0_false =
        extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c0_false, &b0_false);
    assert!(
        b0_false
            .iter()
            .any(|b| b.span.slice(&doc).contains("AfterFieldInSdt")),
        "AfterFieldInSdt must be covered by a protected barrier when include_sdt=false, got {b0_false:?}"
    );

    // p0 with include_sdt = true: AfterFieldInSdt IS editable, separated from " ok" by </w:sdtContent></w:sdt>.
    let c0_true = extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_eq!(
        c0_true
            .iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["AfterFieldInSdt", " ok"]
    );
    let b0_true = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c0_true, &b0_true);
    assert!(
        b0_true
            .iter()
            .any(|b| b.span.slice(&doc).contains("</w:sdt>")),
        "closing </w:sdt> between AfterFieldInSdt and ok must emit a barrier when include_sdt=true, got {b0_true:?}"
    );

    // p1 with include_sdt = true: citation SDT trailing run TrailCit is NOT editable and MUST be protected.
    let c1_true = extract_editable_clusters_with_opts(&doc, idx.paragraphs[1].span, true).unwrap();
    assert_eq!(
        c1_true
            .iter()
            .map(|c| c.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec![" ok"]
    );
    let b1_true = extract_protected_barriers_with_opts(&doc, idx.paragraphs[1].span, true).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c1_true, &b1_true);
    assert!(
        b1_true
            .iter()
            .any(|b| b.span.slice(&doc).contains("TrailCit")),
        "TrailCit inside citation SDT must be protected when include_sdt=true, got {b1_true:?}"
    );
}

#[test]
fn crossing_field_from_blocking_sdt_out_protects_field_result() {
    let doc = wrap_doc(
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="FieldBox"/></w:sdtPr><w:sdtContent><w:r><w:t>InSdt</w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF </w:instrText></w:r></w:sdtContent></w:sdt><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig 4</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> ok</w:t></w:r></w:p>"#,
    );
    let idx = DocumentIndex::parse(&doc).unwrap();
    let c = extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_eq!(
        c.iter()
            .map(|cl| cl.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec![" ok"]
    );
    let b = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c, &b);
    let fig_barrier = b
        .iter()
        .find(|br| br.span.slice(&doc).contains("Fig 4"))
        .expect("Fig 4 outside blocking SDT must be covered by a Field barrier");
    assert_eq!(fig_barrier.kind, BarrierKind::Field);
    assert_eq!(fig_barrier.visible_text, "Fig 4");
}

#[test]
fn sdt_pr_elements_do_not_emit_overlapping_barriers_when_include_sdt_true() {
    let doc = wrap_doc(
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="Box"/><w:tab/><w:del w:id="1" w:author="A"><w:r><w:delText>x</w:delText></w:r></w:del><w:r><w:t>a</w:t><w:t>b</w:t></w:r></w:sdtPr><w:sdtContent><w:r><w:t>ok</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
    );
    let idx = DocumentIndex::parse(&doc).unwrap();
    let c = extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_eq!(
        c.iter()
            .map(|cl| cl.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["ok"]
    );
    let b = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c, &b);
    assert_eq!(b.len(), 2);
}

#[test]
fn inline_del_and_sdt_inside_run_and_rpr_alternate_content_stay_consistent() {
    let doc = wrap_doc(
        r#"<w:p><w:r><w:t>a</w:t><w:del w:id="1" w:author="A"><w:delText>b</w:delText></w:del></w:r><w:r><w:t>c</w:t><w:sdt><w:sdtContent><w:r><w:t>d</w:t></w:r></w:sdtContent></w:sdt></w:r><w:r><w:rPr><mc:AlternateContent><mc:Choice Requires="w14"><w:b/></mc:Choice><mc:Fallback><w:i/></mc:Fallback></mc:AlternateContent></w:rPr><w:t>Styled</w:t></w:r></w:p>"#,
    );
    let idx = DocumentIndex::parse(&doc).unwrap();
    let c = extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_eq!(
        c.iter()
            .map(|cl| cl.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["Styled"]
    );
    let b = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, false).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c, &b);
    assert_eq!(b.len(), 2);
}

#[test]
fn citation_tag_inside_deleted_nested_sdt_does_not_taint_outer_editable_sdt() {
    let doc = wrap_doc(
        r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="Outer"/></w:sdtPr><w:sdtContent><w:r><w:t>Lead </w:t></w:r><w:del w:id="1" w:author="A"><w:sdt><w:sdtPr><w:tag w:val="ZOTERO_CITATION"/></w:sdtPr><w:sdtContent><w:r><w:delText>old</w:delText></w:r></w:sdtContent></w:sdt></w:del><w:r><w:t> Tail</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
    );
    let idx = DocumentIndex::parse(&doc).unwrap();
    let c = extract_editable_clusters_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_eq!(
        c.iter()
            .map(|cl| cl.combined_text.as_str())
            .collect::<Vec<_>>(),
        vec!["Lead ", " Tail"]
    );
    let b = extract_protected_barriers_with_opts(&doc, idx.paragraphs[0].span, true).unwrap();
    assert_barriers_strict_and_disjoint(&doc, &c, &b);
    assert_eq!(b.len(), 3);
    assert_eq!(b[1].kind, BarrierKind::Other);
}

#[test]
fn indexed_context_extraction_matches_stateless_across_multi_paragraph_fields_and_scopes() {
    let doc = wrap_doc(concat!(
        // p0: fldChar inside pPr, del, moveFrom, and mc:Fallback must be ignored;
        // then begins an outer field spanning multiple paragraphs.
        r#"<w:p>"#,
        r#"<w:pPr><w:rPr><w:fldChar w:fldCharType="begin"/></w:rPr></w:pPr>"#,
        r#"<w:del w:id="1" w:author="A"><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:del>"#,
        r#"<w:moveFrom w:id="2" w:author="A"><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:moveFrom>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>Start </w:t></w:r></mc:Choice>"#,
        r#"<mc:Fallback><w:r><w:fldChar w:fldCharType="begin"/></w:r></mc:Fallback></mc:AlternateContent>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> TOC \o "1-3" </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Entry 1</w:t></w:r>"#,
        r#"</w:p>"#,
        // p1: inside outer field, opens nested field and embeds a textbox with its own field
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> PAGEREF _Toc1 </w:instrText></w:r>"#,
        r#"<w:r><w:drawing><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>BoxBefore</w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>BoxInside</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> BoxAfter</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></w:drawing></w:r>"#,
        r#"</w:p>"#,
        // p2: closes inner field and outer field, then resumes editable text
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>12</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"<w:r><w:t>Resume</w:t></w:r>"#,
        r#"</w:p>"#,
    ));

    let idx = DocumentIndex::parse(&doc).unwrap();
    assert_eq!(idx.paragraphs.len(), 5);

    // Non-sequential lookup order verifies O(log K) binary search independence from iteration order.
    for p_idx in [4usize, 2, 0, 3, 1] {
        let para = &idx.paragraphs[p_idx];
        let incoming = idx.incoming_complex_fields(para.span.start);
        for include_sdt in [false, true] {
            let c_stateless =
                extract_editable_clusters_with_opts(&doc, para.span, include_sdt).unwrap();
            let c_indexed =
                extract_editable_clusters_with_context(&doc, para.span, include_sdt, incoming)
                    .unwrap();
            assert_eq!(
                c_indexed
                    .iter()
                    .map(|c| c.combined_text.as_str())
                    .collect::<Vec<_>>(),
                c_stateless
                    .iter()
                    .map(|c| c.combined_text.as_str())
                    .collect::<Vec<_>>(),
                "cluster mismatch at p{p_idx}"
            );

            let b_stateless =
                extract_protected_barriers_with_opts(&doc, para.span, include_sdt).unwrap();
            let b_indexed =
                extract_protected_barriers_with_context(&doc, para.span, include_sdt, incoming)
                    .unwrap();
            assert_eq!(b_indexed, b_stateless, "barrier mismatch at p{p_idx}");
            assert_barriers_strict_and_disjoint(&doc, &c_indexed, &b_indexed);
        }
    }

    // Check specific expected incoming stacks:
    // p0 (body): []
    assert_eq!(
        idx.incoming_complex_fields(idx.paragraphs[0].span.start),
        &[]
    );
    // p1 (body): [true]
    assert_eq!(
        idx.incoming_complex_fields(idx.paragraphs[1].span.start),
        &[true]
    );
    // p2 (textbox p0): [] (isolated from body's open fields)
    assert!(idx.paragraphs[2].in_textbox);
    assert_eq!(
        idx.incoming_complex_fields(idx.paragraphs[2].span.start),
        &[]
    );
    // p3 (textbox p1): [true] (inherits textbox's own open field)
    assert!(idx.paragraphs[3].in_textbox);
    assert_eq!(
        idx.incoming_complex_fields(idx.paragraphs[3].span.start),
        &[true]
    );
    // p4 (body p2): [true, false] (textbox closed, outer + inner body fields still open)
    assert!(!idx.paragraphs[4].in_textbox);
    assert_eq!(
        idx.incoming_complex_fields(idx.paragraphs[4].span.start),
        &[true, false]
    );
}
