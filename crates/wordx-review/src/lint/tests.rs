use super::nomenclature::is_keywords_para;
use super::*;

#[test]
fn audit_document_fonts_flags_os_specific_and_allows_portable_and_cambria_math() {
    let portable_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr><w:t>Hello</w:t></w:r>"#,
        r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>x</m:t></m:r></m:oMath></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let rep_ok = audit_document_fonts(portable_doc, None);
    assert!(rep_ok.portable_only);
    assert!(rep_ok.drift_warnings.is_empty());
    let idx_ok = DocumentIndex::parse(portable_doc).unwrap();
    assert!(lint_document(portable_doc, &idx_ok, LintProfile::Nature).is_empty());

    let drift_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="微软雅黑"/></w:rPr><w:t>Windows drift</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Aptos" w:eastAsia="PingFang SC"/></w:rPr><w:t>macOS drift</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:rPr><w:rFonts w:ascii="Calibri Light" w:cs="Segoe UI"/></w:rPr></w:style></w:styles>"#;

    let rep_drift = audit_document_fonts(drift_doc, Some(styles));
    assert!(!rep_drift.portable_only);
    let flagged: Vec<&str> = rep_drift
        .fonts
        .iter()
        .filter(|f| f.os_specific)
        .map(|f| f.name.as_str())
        .collect();
    assert!(flagged.contains(&"Calibri"));
    assert!(flagged.contains(&"微软雅黑"));
    assert!(flagged.contains(&"Aptos"));
    assert!(flagged.contains(&"PingFang SC"));
    assert!(flagged.contains(&"Calibri Light"));
    assert!(flagged.contains(&"Segoe UI"));
    assert!(
        rep_drift
            .drift_warnings
            .iter()
            .all(|w| w.code == "FONT_PLATFORM_DRIFT" && w.severity == LintSeverity::Warning)
    );

    let idx_drift = DocumentIndex::parse(drift_doc).unwrap();
    let lint_issues = lint_document(drift_doc, &idx_drift, LintProfile::General);
    assert!(lint_issues.iter().any(|i| i.code == "FONT_PLATFORM_DRIFT"));

    let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t> leading</w:t></w:r></w:p></w:body></w:document>"#;
    let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
    let combined =
        lint_document_with_styles(clean_doc, Some(styles), &idx_clean, LintProfile::General);
    assert!(combined.iter().any(|i| i.code == "W001"));
    assert!(
        combined
            .iter()
            .any(|i| i.code == "FONT_PLATFORM_DRIFT" && i.snippet.contains("Segoe UI"))
    );
}

#[test]
fn cjk_layout_drift_warns_without_doc_grid_or_east_asia_and_passes_when_fixed() {
    let bad_cjk = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><w:t>这是一段用于跨平台学术排版网格与东亚字体检测的中文测试正文，超过二十个汉字字符。</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
        r#"</w:body></w:document>"#
    );
    let idx_bad = DocumentIndex::parse(bad_cjk).unwrap();
    let issues_bad = lint_document(bad_cjk, &idx_bad, LintProfile::Academic);
    let cjk_warnings: Vec<&LintIssue> = issues_bad
        .iter()
        .filter(|i| i.code == "CJK_LAYOUT_DRIFT")
        .collect();
    assert_eq!(cjk_warnings.len(), 2);
    assert!(cjk_warnings.iter().any(|i| i.message.contains("docGrid")));
    assert!(
        cjk_warnings
            .iter()
            .any(|i| i.message.contains("w:eastAsia"))
    );

    let good_cjk = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>这是一段用于跨平台学术排版网格与东亚字体检测的中文测试正文，超过二十个汉字字符。</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:docGrid w:type="linesAndChars" w:linePitch="317" w:charSpace="9807"/></w:sectPr>"#,
        r#"</w:body></w:document>"#
    );
    let idx_good = DocumentIndex::parse(good_cjk).unwrap();
    let issues_good = lint_document(good_cjk, &idx_good, LintProfile::Academic);
    assert!(!issues_good.iter().any(|i| i.code == "CJK_LAYOUT_DRIFT"));
}

#[test]
fn lint_academic_prechecks_and_cached_regexes_work() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Clean academic sentence with 1990–2020 and −3.5 and p &lt; 0.01.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>From 1990-2020 the trend was -2.5 (P &lt; 0.05).</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document(doc, &idx, LintProfile::Academic);
    assert!(issues.iter().all(|i| i.para_idx == Some(1)));
    assert_eq!(issues.iter().filter(|i| i.code == "W005").count(), 2);
    assert_eq!(issues.iter().filter(|i| i.code == "W006").count(), 1);
}

#[test]
fn pagination_lint_pag001_and_pag002_resolve_based_on_inheritance() {
    let styles = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="CustomHeadingGood"><w:name w:val="Custom Heading Good"/><w:basedOn w:val="Heading1"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="CustomHeadingBad"><w:name w:val="Custom Heading Bad"/><w:basedOn w:val="Heading2"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="NoWidowBase"><w:name w:val="No Widow Base"/><w:pPr><w:widowControl w:val="0"/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="NoWidowChild"><w:name w:val="No Widow Child"/><w:basedOn w:val="NoWidowBase"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="CustomHeadingGood"/></w:pPr><w:r><w:t>1. Inherited KeepNext Heading</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="CustomHeadingBad"/></w:pPr><w:r><w:t>1.1 Missing KeepNext Heading</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="CustomHeadingGood"/><w:keepNext w:val="0"/></w:pPr><w:r><w:t>2. Overridden Off Heading</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="NoWidowChild"/></w:pPr><w:r><w:t>Inherited widowControl=0 body.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="NoWidowChild"/><w:widowControl w:val="1"/></w:pPr><w:r><w:t>Overridden widowControl=1 body.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);

    let pag001_paras: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "PAG001")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(pag001_paras, vec![Some(1), Some(2)]);

    let pag002_paras: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "PAG002")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(pag002_paras, vec![Some(3)]);
}

#[test]
fn lint_document_emits_omml002_and_omml003_for_math_runs() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t>Equation:</w:t></w:r><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr><m:t>x-y</m:t></m:r></m:oMath></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document(doc, &idx, LintProfile::Academic);
    assert!(
        issues
            .iter()
            .any(|i| i.code == "OMML002" && i.para_idx == Some(0))
    );
    assert!(
        issues
            .iter()
            .any(|i| i.code == "OMML003" && i.para_idx == Some(0))
    );
}

#[test]
fn submission_profile_detects_sub001_to_sub004_leak_hazards() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:body>"#,
        r#"<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>TODO secret note</w:t></w:r></w:p>"#,
        r#"<w:p><w:ins w:id="1" w:author="Reviewer" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Draft edit.</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:commentRangeStart w:id="0"/><w:r><w:t>Anchored claim.</w:t></w:r><w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let core_xml = concat!(
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
        r#"<dc:creator>Alice Researcher</dc:creator><cp:lastModifiedBy>Bob Lab</cp:lastModifiedBy>"#,
        r#"</cp:coreProperties>"#,
    );
    let app_xml = concat!(
        r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
        r#"<Company>Ocean Institute</Company>"#,
        r#"</Properties>"#,
    );
    let comments_xml = concat!(
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:comment w:id="0" w:author="Reviewer" w:date="2026-01-01T00:00:00Z"><w:p><w:r><w:t>Check stat</w:t></w:r></w:p></w:comment>"#,
        r#"</w:comments>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    let mut issues = lint_document(doc, &idx, LintProfile::Submission);
    issues.extend(lint_submission_package_parts(
        doc,
        &idx,
        Some(core_xml),
        Some(app_xml),
        Some(comments_xml),
        None,
    ));

    for code in ["SUB001", "SUB002", "SUB003", "SUB004"] {
        assert!(
            issues
                .iter()
                .any(|i| i.code == code && i.severity == LintSeverity::Error),
            "expected error {code}, got {issues:?}"
        );
    }
    // SUB003 should not be duplicated across document anchors + comments.xml.
    assert_eq!(issues.iter().filter(|i| i.code == "SUB003").count(), 1);
}

#[test]
fn academic_profile_does_not_emit_sub004_when_only_docprops_exist() {
    let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Clean manuscript text.</w:t></w:r></w:p></w:body></w:document>"#;
    let idx = DocumentIndex::parse(clean_doc).unwrap();
    let academic_issues = lint_document(clean_doc, &idx, LintProfile::Academic);
    assert!(
        academic_issues.is_empty(),
        "unexpected issues: {academic_issues:?}"
    );
}

#[test]
fn lint_emits_xref001_broken_refs_and_xref002_orphan_captions_and_passes_when_fixed() {
    let bad_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t xml:space="preserve">Broken page ref: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _GoneTarget \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>4</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> and broken ref: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _MissingFig \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 9</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Figure 1. Referenced figure.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>See Figure 1 for context.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Figure 2. Unreferenced orphan figure.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Table 1. Unreferenced orphan table.</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let idx_bad = DocumentIndex::parse(bad_doc).unwrap();
    let issues_bad = lint_document(bad_doc, &idx_bad, LintProfile::Academic);
    let xref001: Vec<&LintIssue> = issues_bad.iter().filter(|i| i.code == "XREF001").collect();
    let xref002: Vec<&LintIssue> = issues_bad.iter().filter(|i| i.code == "XREF002").collect();
    assert_eq!(xref001.len(), 2, "issues: {issues_bad:?}");
    assert!(xref001.iter().all(|i| i.severity == LintSeverity::Error));
    assert!(
        xref001
            .iter()
            .any(|i| i.message.contains("PAGEREF") && i.message.contains("_GoneTarget"))
    );
    assert!(
        xref001
            .iter()
            .any(|i| i.message.contains("REF") && i.message.contains("_MissingFig"))
    );
    assert_eq!(xref002.len(), 2, "issues: {issues_bad:?}");
    assert!(xref002.iter().all(|i| i.severity == LintSeverity::Warning));
    assert!(xref002.iter().any(|i| i.message.contains("Figure 2")));
    assert!(xref002.iter().any(|i| i.message.contains("Table 1")));

    let good_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _Fig2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. 2</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> on page </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _Fig2 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> and Table 1.</w:t></w:r></w:p>"#,
        r#"<w:p><w:bookmarkStart w:id="1" w:name="_Fig2"/><w:r><w:t>Figure 2. Referenced figure.</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        r#"<w:p><w:r><w:t>Table 1. Referenced table.</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let idx_good = DocumentIndex::parse(good_doc).unwrap();
    let issues_good = lint_document(good_doc, &idx_good, LintProfile::Academic);
    assert!(
        !issues_good
            .iter()
            .any(|i| i.code == "XREF001" || i.code == "XREF002"),
        "{issues_good:?}"
    );
}

#[test]
fn lint_font_table_emits_font001_broken_embed_and_font002_submission_only() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>Safe</w:t></w:r>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="CustomDisplay"/></w:rPr><w:t>Custom</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let ft_xml = concat!(
        r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
        r#"<w:font w:name="BrokenFont"><w:embedRegular r:id="rId1"/></w:font>"#,
        r#"</w:fonts>"#,
    );
    let ft_rels = concat!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/gone.odttf"/>"#,
        r#"</Relationships>"#,
    );
    let parts = vec![
        "word/document.xml".to_string(),
        "word/fontTable.xml".to_string(),
    ];

    let gen_issues = lint_font_table_parts(
        Some(ft_xml),
        Some(ft_rels),
        doc,
        None,
        &parts,
        LintProfile::General,
    );
    assert!(
        gen_issues
            .iter()
            .any(|i| i.code == "FONT001" && i.severity == LintSeverity::Error)
    );
    assert!(!gen_issues.iter().any(|i| i.code == "FONT002"));

    let sub = lint_font_table_parts(
        Some(ft_xml),
        Some(ft_rels),
        doc,
        None,
        &parts,
        LintProfile::Submission,
    );
    assert!(sub.iter().any(|i| i.code == "FONT001"));
    assert!(
        sub.iter()
            .any(|i| i.code == "FONT002" && i.message.contains("CustomDisplay"))
    );
    assert!(
        !sub.iter()
            .any(|i| i.code == "FONT002" && i.message.contains("Times New Roman"))
    );
}

#[test]
fn lint_detects_naked_superscript_citations_and_superscript_leaks_cleanly() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t>Jane Doe</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Example University</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t xml:space="preserve">Flux 10</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r><w:r><w:t xml:space="preserve"> m s</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−1</w:t></w:r><w:r><w:t xml:space="preserve"> on 2</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>nd</w:t></w:r><w:r><w:t xml:space="preserve"> run at 25</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>°</w:t></w:r><w:r><w:t>C.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Circulation weakened</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>40–42</w:t></w:r><w:r><w:t xml:space="preserve"> and</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t xml:space="preserve"> this phrase leaked </w:t></w:r><w:r><w:t>into prose.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
    let naked: Vec<&LintIssue> = nature_issues
        .iter()
        .filter(|i| i.code == "CITE_NAKED_SUPERSCRIPT")
        .collect();
    let leaks: Vec<&LintIssue> = nature_issues
        .iter()
        .filter(|i| i.code == "FMT_SUPERSCRIPT_LEAK")
        .collect();
    assert_eq!(naked.len(), 1, "issues: {nature_issues:?}");
    assert_eq!(naked[0].para_idx, Some(3));
    assert!(naked[0].message.contains("40–42"));
    assert_eq!(leaks.len(), 1, "issues: {nature_issues:?}");
    assert_eq!(leaks[0].para_idx, Some(3));
    assert!(leaks[0].message.contains("this phrase leaked"));

    let sub_issues = lint_document(doc, &idx, LintProfile::Submission);
    assert!(
        sub_issues
            .iter()
            .any(|i| i.code == "CITE_NAKED_SUPERSCRIPT")
    );
    assert!(sub_issues.iter().any(|i| i.code == "FMT_SUPERSCRIPT_LEAK"));
}

#[test]
fn acr001_catches_bounce_backs_and_exempts_headings_and_captions() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Greenhouse gas forcing in benchmark models</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Synthetic greenhouse gas (GHG) drivers alter effective forcing (EF), modifying the adaptive loop (AL) and the finite element method (FEM) (Smith, 2021) (Fig. 1) (II).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Under GHG forcing, AL scales while FEM shifts smoothly (2020).</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Effective forcing and greenhouse gas response</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>1. Greenhouse gas response</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Fig. 1 Observed greenhouse gases and effective forcing changes.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Extended Data Fig. 2 Changes in adaptive loop and finite element method.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Table 1 Summary of greenhouse gas experiments.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Caption"/></w:pPr><w:r><w:t>图1 Greenhouse gas sensitivity.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>These greenhouse gases increase effective forcing across the finite element method.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();

    let gen_issues = lint_document(doc, &idx, LintProfile::General);
    assert!(gen_issues.iter().all(|i| i.code != "ACR001"));

    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document(doc, &idx, prof);
        let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
        assert_eq!(
            acr001.len(),
            3,
            "expected 3 ACR001 bounce-backs in final body para only: {acr001:?}"
        );
        assert!(acr001.iter().all(|i| i.para_idx == Some(9)));
        assert!(acr001.iter().any(|i| i.message.contains("GHG")));
        assert!(acr001.iter().any(|i| i.message.contains("EF")));
        assert!(acr001.iter().any(|i| i.message.contains("FEM")));
    }
}

#[test]
fn acr002_catches_bureaucratic_plurals_and_ignores_math_and_trig() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t>We analyze greenhouse gas(es), solver model(s), and forcing trend(s), plus cos(s) and max(s).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Inside math: </w:t></w:r><m:oMath><m:r><m:t>model(s) + cos(s)</m:t></m:r></m:oMath><w:r><w:t>.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    assert!(
        lint_document(doc, &idx, LintProfile::General)
            .iter()
            .all(|i| i.code != "ACR002")
    );

    let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
    let acr002: Vec<_> = nature_issues
        .iter()
        .filter(|i| i.code == "ACR002")
        .collect();
    assert_eq!(acr002.len(), 3, "{acr002:?}");
    assert!(acr002.iter().all(|i| i.para_idx == Some(0)));
    assert!(acr002.iter().any(|i| i.message.contains("gas(es)")));
    assert!(acr002.iter().any(|i| i.message.contains("model(s)")));
    assert!(acr002.iter().any(|i| i.message.contains("trend(s)")));
}

#[test]
fn sym001_catches_duplicate_plain_and_omml_symbols_and_ignores_units_panels() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t>The spectral damping (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) and residual norm (ERNx) measure solver stability.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Later, the damping </w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t> and error norm ERNx change smoothly at 500 (hPa), 100 (km), 10 (yr), 5 (m s−1), f(ψ), panel (a), panel (b), and eq (1).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Fig. 1 The damping (ψ) and norm (ERNx) across panels (a)–(h).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Repeating damping (ψ) and norm (</w:t></w:r><m:oMath><m:sSub><m:e><m:r><m:t>ERN</m:t></m:r></m:e><m:sub><m:r><m:t>x</m:t></m:r></m:sub></m:sSub></m:oMath><w:r><w:t>) at 850 (hPa) and panel (c).</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    assert!(
        lint_document(doc, &idx, LintProfile::General)
            .iter()
            .all(|i| i.code != "SYM001")
    );

    let nature_issues = lint_document(doc, &idx, LintProfile::Nature);
    let sym001: Vec<_> = nature_issues
        .iter()
        .filter(|i| i.code == "SYM001")
        .collect();
    assert_eq!(sym001.len(), 2, "{sym001:?}");
    assert!(sym001.iter().all(|i| i.para_idx == Some(3)));
    assert!(sym001.iter().any(|i| i.message.contains("damping (ψ)")));
    assert!(sym001.iter().any(|i| i.message.contains("norm (ERNx)")));
}

#[test]
fn academic_nomenclature_1500_paragraphs_stays_clean() {
    let mut doc = String::from(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
    );
    doc.push_str(
            r#"<w:p><w:r><w:t>Effective forcing (EF) and damping ratio (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) are diagnosed.</w:t></w:r></w:p>"#,
        );
    for i in 1..1500 {
        doc.push_str(&format!(
                r#"<w:p><w:r><w:t>In simulation {i}, EF drives changes in damping ratio ψ without bounce-backs.</w:t></w:r></w:p>"#
            ));
    }
    doc.push_str("</w:body></w:document>");
    let idx = DocumentIndex::parse(&doc).unwrap();
    let issues = lint_document(&doc, &idx, LintProfile::Nature);
    assert!(
        issues
            .iter()
            .all(|i| !matches!(i.code.as_str(), "ACR001" | "ACR002" | "SYM001")),
        "{issues:?}"
    );
}

#[test]
fn fmt_stray_outline_lvl_and_fmt_hidden_all_caps() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>1. Methods in kg and m/s</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>Panel (a) wind speed 10 m/s and Td 280 K, plus 5 kg and s-1.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="9"/></w:pPr><w:r><w:rPr><w:caps w:val="0"/></w:rPr><w:t>Clean override (b) 4 m/s.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();

    let general_issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::General);
    assert!(general_issues.iter().all(|i| !matches!(
        i.code.as_str(),
        "FMT_STRAY_OUTLINE_LVL" | "FMT_HIDDEN_ALL_CAPS"
    )));

    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document_with_styles(doc, Some(styles), &idx, prof);
        let stray: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
            .collect();
        let caps: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FMT_HIDDEN_ALL_CAPS")
            .collect();
        assert_eq!(stray.len(), 1, "{stray:?}");
        assert_eq!(stray[0].para_idx, Some(1));
        assert_eq!(caps.len(), 1, "{caps:?}");
        assert_eq!(caps[0].para_idx, Some(1));
    }
}

#[test]
fn num_font_desync_and_duplicate_heading_rules() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:b/><w:color w:val="000000"/><w:sz w:val="28"/></w:rPr></w:style>"#,
        r#"</w:styles>"#,
    );
    let numbering = concat!(
        r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Calibri"/><w:color w:val="FF0000"/><w:sz w:val="24"/></w:rPr></w:lvl></w:abstractNum>"#,
        r#"<w:abstractNum w:abstractNumId="2"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:color w:val="000000"/><w:sz w:val="28"/></w:rPr></w:lvl></w:abstractNum>"#,
        r#"<w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>"#,
        r#"<w:num w:numId="2"><w:abstractNumId w:val="2"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride></w:num>"#,
        r#"</w:numbering>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>1. First section</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>1. Reset section</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_numbering(
        doc,
        Some(styles),
        Some(numbering),
        &idx,
        LintProfile::Nature,
    );
    let desync: Vec<_> = issues
        .iter()
        .filter(|i| i.code == "NUM_FONT_DESYNC")
        .collect();
    let dup: Vec<_> = issues
        .iter()
        .filter(|i| i.code == "NUM_DUPLICATE_HEADING")
        .collect();
    assert_eq!(desync.len(), 1, "{desync:?}");
    assert_eq!(desync[0].para_idx, Some(0));
    assert_eq!(dup.len(), 1, "{dup:?}");
    assert_eq!(dup[0].para_idx, Some(1));

    // After syncing numId=1 lvl 0 and using consistent numId=1 on both headings, both rules clear.
    let (synced_nxml, _) = crate::numbering::sync_heading_numbering_fonts(
        doc,
        numbering,
        Some(styles),
        &[0],
        Some("Heading1"),
        &crate::format::TextFormatSpec {
            font: Some("Times New Roman".to_string()),
            size_pt: Some(14.0),
            color: Some("000000".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let clean_doc = doc.replace(r#"<w:numId w:val="2"/>"#, r#"<w:numId w:val="1"/>"#);
    let clean_idx = DocumentIndex::parse(&clean_doc).unwrap();
    let clean_issues = lint_document_with_numbering(
        &clean_doc,
        Some(styles),
        Some(&synced_nxml),
        &clean_idx,
        LintProfile::Nature,
    );
    assert!(
        clean_issues
            .iter()
            .all(|i| !matches!(i.code.as_str(), "NUM_FONT_DESYNC" | "NUM_DUPLICATE_HEADING")),
        "{clean_issues:?}"
    );
}

#[test]
fn cjk_bib_snap_to_grid_and_linenum_suppressed() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/></w:style>"#,
        r#"<w:style w:type="table" w:styleId="TableNormal"><w:name w:val="Normal Table"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[1] Reference entry without snapToGrid=0.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[2] Zotero bib entry.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableNormal"/><w:tblBorders><w:top w:val="none"/><w:bottom w:val="none"/></w:tblBorders></w:tblPr><w:tr><w:tc><w:p><w:r><w:t>Cell 1</w:t></w:r></w:p><w:p><w:r><w:t>Cell 2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:p><w:r><w:drawing><wp:anchor><wp:positionH relativeFrom="margin"><wp:posOffset>-360000</wp:posOffset></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV></wp:anchor></w:drawing></w:r></w:p>"#,
        r#"<w:sectPr><w:lnNumType w:countBy="1" w:restart="continuous"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Nature);

    let cjk: Vec<_> = issues
        .iter()
        .filter(|i| i.code == "CJK_LAYOUT_DRIFT")
        .collect();
    let lay: Vec<_> = issues
        .iter()
        .filter(|i| i.code == "LAY_LINENUM_SUPPRESSED")
        .collect();
    assert_eq!(cjk.len(), 2, "{cjk:?}");
    assert_eq!(lay.len(), 2, "{lay:?}");

    // Clean counterpart with snapToGrid=0 on Bibliography style + Zotero bib para, and bordered table + positive offset.
    let clean_styles = styles.replace(
        r#"<w:name w:val="Bibliography"/></w:style>"#,
        r#"<w:name w:val="Bibliography"/><w:pPr><w:snapToGrid w:val="0"/></w:pPr></w:style>"#,
    );
    let clean_doc = doc
            .replace(
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/>"#,
                r#"<w:p><w:pPr><w:snapToGrid w:val="0"/></w:pPr><w:r><w:fldChar w:fldCharType="begin"/>"#,
            )
            .replace(
                r#"<w:top w:val="none"/><w:bottom w:val="none"/>"#,
                r#"<w:top w:val="single"/><w:bottom w:val="single"/>"#,
            )
            .replace("<wp:posOffset>-360000</wp:posOffset>", "<wp:posOffset>360000</wp:posOffset>");
    let clean_idx = DocumentIndex::parse(&clean_doc).unwrap();
    let clean_issues = lint_document_with_styles(
        &clean_doc,
        Some(&clean_styles),
        &clean_idx,
        LintProfile::Nature,
    );
    assert!(
        clean_issues.iter().all(|i| !matches!(
            i.code.as_str(),
            "CJK_LAYOUT_DRIFT" | "LAY_LINENUM_SUPPRESSED"
        )),
        "{clean_issues:?}"
    );
}

#[test]
fn word_for_windows_refusal_triggers_are_flagged_and_clean_counterparts_pass() {
    // 1. Trigger (c) via lint_document: nested <w:sdt> inside <w:sdtContent>
    let nested_sdt_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="1"/></w:sdtPr><w:sdtContent>"#,
        r#"<w:p><w:sdt><w:sdtPr><w:id w:val="2"/></w:sdtPr><w:sdtContent><w:r><w:t>Inner</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        r#"</w:sdtContent></w:sdt>"#,
        r#"</w:body></w:document>"#,
    );
    let nested_idx = DocumentIndex::parse(nested_sdt_doc).unwrap();
    let doc_issues = lint_document(nested_sdt_doc, &nested_idx, LintProfile::General);
    let sdt_hits: Vec<_> = doc_issues
        .iter()
        .filter(|i| i.code == "WIN_NESTED_SDT")
        .collect();
    assert_eq!(sdt_hits.len(), 1, "{doc_issues:?}");
    assert_eq!(sdt_hits[0].severity, LintSeverity::Error);
    assert_eq!(sdt_hits[0].para_idx, Some(0));

    // Sibling (non-nested) <w:sdt> elements must not trigger WIN_NESTED_SDT.
    let sibling_sdt_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="1"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>First</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="2"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Second</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
        r#"</w:body></w:document>"#,
    );
    let sibling_idx = DocumentIndex::parse(sibling_sdt_doc).unwrap();
    assert!(
        lint_document(sibling_sdt_doc, &sibling_idx, LintProfile::General)
            .iter()
            .all(|i| i.code != "WIN_NESTED_SDT")
    );

    // 2. Trigger (a), (b), and (c) via lint_word_windows_refusal_parts
    let doc_with_endnote_pr = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:endnotePr><w:numFmt w:val="lowerRoman"/></w:endnotePr></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let settings_with_fn_pr = concat!(
        r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:footnotePr><w:numFmt w:val="decimal"/></w:footnotePr>"#,
        r#"</w:settings>"#,
    );
    let custom_mark_final = concat!(
        r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" "#,
        r#"xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
        r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="_MarkAsFinal"><vt:bool>true</vt:bool></property>"#,
        r#"</Properties>"#,
    );
    let numbering_two_pic_bullets = concat!(
        r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:numPicBullet w:numPicBulletId="0"/><w:numPicBullet w:numPicBulletId="1"/>"#,
        r#"</w:numbering>"#,
    );
    let header_nested_sdt = concat!(
        r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p><w:r><w:t>H</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt>"#,
        r#"</w:hdr>"#,
    );
    let parts_missing_notes = vec![
        "word/document.xml".to_string(),
        "word/settings.xml".to_string(),
        "word/numbering.xml".to_string(),
        "docProps/custom.xml".to_string(),
        "word/header1.xml".to_string(),
    ];

    let triggers = lint_word_windows_refusal_parts(
        &parts_missing_notes,
        doc_with_endnote_pr,
        Some(settings_with_fn_pr),
        Some(numbering_two_pic_bullets),
        Some(custom_mark_final),
        &[("word/header1.xml", header_nested_sdt)],
        true,
    );
    assert_eq!(
        triggers
            .iter()
            .filter(|i| i.code == "WIN_MISSING_NOTES_PART")
            .count(),
        2,
        "{triggers:?}"
    );
    assert_eq!(
        triggers
            .iter()
            .filter(|i| i.code == "WIN_MARK_FINAL_PIC_BULLET")
            .count(),
        1,
        "{triggers:?}"
    );
    assert_eq!(
        triggers
            .iter()
            .filter(|i| i.code == "WIN_NESTED_SDT")
            .count(),
        1,
        "{triggers:?}"
    );

    // Clean counterparts: notes parts present, only 1 numPicBullet, _MarkAsFinal=false, no nested SDT.
    let mut parts_with_notes = parts_missing_notes;
    parts_with_notes.push("word/footnotes.xml".to_string());
    parts_with_notes.push("word/endnotes.xml".to_string());
    let numbering_one_pic_bullet = concat!(
        r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:numPicBullet w:numPicBulletId="0"/>"#,
        r#"</w:numbering>"#,
    );
    let clean = lint_word_windows_refusal_parts(
        &parts_with_notes,
        doc_with_endnote_pr,
        Some(settings_with_fn_pr),
        Some(numbering_one_pic_bullet),
        Some(custom_mark_final),
        &[],
        true,
    );
    assert!(clean.is_empty(), "{clean:?}");

    let custom_not_final = custom_mark_final.replace(">true<", ">false<");
    let clean_not_final = lint_word_windows_refusal_parts(
        &parts_with_notes,
        doc_with_endnote_pr,
        Some(settings_with_fn_pr),
        Some(numbering_two_pic_bullets),
        Some(&custom_not_final),
        &[],
        true,
    );
    assert!(clean_not_final.is_empty(), "{clean_not_final:?}");
}

#[test]
fn acr001_skips_references_headings_and_resets_at_appendix_or_supplementary() {
    for (ref_heading, reset_heading) in [
        ("References", "Appendix"),
        ("Reference", "Appendix A"),
        ("Bibliography", "Supplementary Information"),
        ("Works Cited", "Extended Data"),
        ("Literature Cited", "Methods"),
        ("参考文献", "附录"),
    ] {
        let doc = format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Global Circulation (GC) responds to thermal forcing.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:t>{ref_heading}</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Smith, A. et al. Global Circulation changes in Synthetic Benchmark Models (SBM). Journal of Examples 12, 34–45 (2020).</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>1. Jones, B. Global Circulation diagnostics without period</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>2. Lee, C. More Global Circulation notes in Journal of Examples (2021).</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:t>{reset_heading}</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>In this section, Synthetic Benchmark Models and Global Circulation are compared.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            ref_heading = ref_heading,
            reset_heading = reset_heading,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let issues = lint_document(&doc, &idx, LintProfile::Nature);
        let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
        assert_eq!(
            acr001.len(),
            1,
            "heading pair ({ref_heading} -> {reset_heading}) should flag only post-reset body GC bounce-back (not refs or spurious SBM decl): {acr001:?}"
        );
        assert_eq!(acr001[0].para_idx, Some(6));
        assert!(acr001[0].message.contains("GC"));
    }

    // Plain Normal-style References heading followed by plain Normal-style Supplementary Information reset.
    let plain_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Global Circulation (GC) is evaluated across runs.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>References</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Smith, A. Global Circulation dynamics in Reference Test Suite (RTS). Journal of Examples (2020).</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Information</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Here Reference Test Suite and Global Circulation are analyzed.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let plain_idx = DocumentIndex::parse(plain_doc).unwrap();
    let plain_acr: Vec<_> = lint_document(plain_doc, &plain_idx, LintProfile::Academic)
        .into_iter()
        .filter(|i| i.code == "ACR001")
        .collect();
    assert_eq!(plain_acr.len(), 1, "{plain_acr:?}");
    assert_eq!(plain_acr[0].para_idx, Some(4));
    assert!(plain_acr[0].message.contains("GC"));

    // A table header cell labeled "References" must not poison later body paragraphs.
    let table_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Global Circulation (GC) is compared across datasets.</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Dataset</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>References</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:p><w:r><w:t>After the table, Global Circulation weakens steadily.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let table_idx = DocumentIndex::parse(table_doc).unwrap();
    let table_acr: Vec<_> = lint_document(table_doc, &table_idx, LintProfile::Nature)
        .into_iter()
        .filter(|i| i.code == "ACR001")
        .collect();
    assert_eq!(table_acr.len(), 1, "{table_acr:?}");
    assert_eq!(table_acr[0].para_idx, Some(3));
}

#[test]
fn acr001_skips_bib_fields_bib_styles_and_standalone_numbered_entries() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="CustomRef"><w:name w:val="Zotero Bibliography"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="RefChild"><w:name w:val="Custom Entry"/><w:basedOn w:val="CustomRef"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Global Circulation (GC) drives regional transport.</w:t></w:r></w:p>"#,
        // Multi-paragraph ZOTERO_BIBL field (p1..=p2)
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Smith, A. Global Circulation variability in Coupled Model Grid (CMG). Journal of Examples 10, 1–8 (2020).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Jones, B. Global Circulation trends. Journal of Examples 11, 9–14 (2021).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // EndNote EN.REFLIST field (p3)
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Lee, C. Global Circulation response (2022).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // NoteExpress bibliography fields (p4, p5)
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN NE.Bib </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Chen, D. Global Circulation diagnostics (2023).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:fldSimple w:instr=" ADDIN NoteExpressBib "><w:r><w:t>Wang, F. Global Circulation synthesis (2024).</w:t></w:r></w:fldSimple></w:p>"#,
        // Bibliography-styled paragraph via basedOn inheritance (p6)
        r#"<w:p><w:pPr><w:pStyle w:val="RefChild"/></w:pPr><w:r><w:t>Brown, E. Global Circulation atlas. Journal of Examples (2019).</w:t></w:r></w:p>"#,
        // Standalone numbered and bracketed reference entries without heading/style/field (p7, p8)
        r#"<w:p><w:r><w:t>1. Smith, A. et al. Global Circulation sensitivity in Boundary Layer Scheme (BLS). Journal of Examples 14, 22–35 (2020).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>[1] Smith, A. Global Circulation benchmarks in Journal of Examples.</w:t></w:r></w:p>"#,
        // Ordinary numbered prose item MUST still be checked (p9)
        r#"<w:p><w:r><w:t>1. Global Circulation weakens while Coupled Model Grid and Boundary Layer Scheme remain steady.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Nature);
    let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
    assert_eq!(
        acr001.len(),
        1,
        "only ordinary numbered body para p9 should emit ACR001 for GC (and neither CMG nor BLS should leak): {acr001:?}"
    );
    assert_eq!(acr001[0].para_idx, Some(9));
    assert!(acr001[0].message.contains("GC"));
}

#[test]
fn acr001_skips_standalone_captions_in_normal_style_and_flags_body_after_captions() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Global Circulation (GC) is tracked across experiments.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Fig. 1</w:t></w:r><w:r><w:t xml:space="preserve"> | Global Circulation trends in Synthetic Case Study (SCS).</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Fig. 2. Global Circulation profiles across seasons.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Figure 3: Global Circulation sensitivity across latitudes.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Extended Data Fig. 2 | Global Circulation anomalies.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Extended Data Figure 3 – Global Circulation diagnostics.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Fig. 1 | Global Circulation variance.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Figure S2: Global Circulation robustness.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Table 1 | Summary of Global Circulation simulations.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Extended Data Table 1. Global Circulation parameters.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Supplementary Table 2 — Global Circulation list.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>图1 Global Circulation 模拟变化。</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>表1 Global Circulation 参数表。</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>附图1：Global Circulation 补充图。</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>附表1 - Global Circulation 补充表。</w:t></w:r></w:p>"#,
        // Real body bounce-back after captions (p15) and body prose starting with `Fig. 1 shows...` (p16)
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>After the captions, Global Circulation and Synthetic Case Study appear in body text.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Fig. 1 shows that Global Circulation weakens under forcing.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document(doc, &idx, LintProfile::Nature);
    let acr001: Vec<_> = issues.iter().filter(|i| i.code == "ACR001").collect();
    assert_eq!(
        acr001.len(),
        2,
        "expected ACR001 only in body paragraphs p15 and p16 (and no spurious SCS decl from Fig. 1): {acr001:?}"
    );
    let paras: Vec<Option<usize>> = acr001.iter().map(|i| i.para_idx).collect();
    assert_eq!(paras, vec![Some(15), Some(16)]);
    assert!(acr001.iter().all(|i| i.message.contains("GC")));
}

#[test]
fn font_platform_drift_skips_whitespace_only_runs_and_keeps_visible_drift() {
    let ws_only_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><w:t>Portable prose</w:t></w:r>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="PingFang SC"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Aptos" w:eastAsia="微软雅黑"/></w:rPr><w:t xml:space="preserve">   </w:t></w:r>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:tab/></w:r>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><w:t>continues cleanly.</w:t></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let rep_ws = audit_document_fonts(ws_only_doc, None);
    assert!(
        rep_ws.portable_only && rep_ws.drift_warnings.is_empty(),
        "whitespace-only runs should not trigger FONT_PLATFORM_DRIFT: {rep_ws:?}"
    );
    let idx_ws = DocumentIndex::parse(ws_only_doc).unwrap();
    let lint_ws = lint_document(ws_only_doc, &idx_ws, LintProfile::Nature);
    assert!(
        lint_ws.iter().all(|i| i.code != "FONT_PLATFORM_DRIFT"),
        "unexpected FONT_PLATFORM_DRIFT on whitespace-only runs: {lint_ws:?}"
    );

    // Visible text run carrying an OS-specific font alongside leading space still triggers drift.
    let visible_drift_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Aptos"/></w:rPr><w:t xml:space="preserve"> visible</w:t></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let rep_vis = audit_document_fonts(visible_drift_doc, None);
    assert!(!rep_vis.portable_only);
    assert_eq!(rep_vis.drift_warnings.len(), 1, "{rep_vis:?}");
    assert!(rep_vis.drift_warnings[0].message.contains("Aptos"));
    assert!(!rep_vis.drift_warnings[0].message.contains("Calibri"));

    // Textbox <w:pPr> and <m:oMath> font drift inside an outer drawing <w:r> must still be caught,
    // while whitespace-only runs inside the textbox stay ignored.
    let textbox_drift_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:drawing><wps:txbx><w:txbxContent>"#,
        r#"<w:p>"#,
        r#"<w:pPr><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:pPr>"#,
        r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Aptos"/></w:rPr><m:t>x</m:t></m:r></m:oMath>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Segoe UI"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>"#,
        r#"</w:p>"#,
        r#"</w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let rep_tb = audit_document_fonts(textbox_drift_doc, None);
    assert!(!rep_tb.portable_only, "{rep_tb:?}");
    assert!(
        rep_tb
            .drift_warnings
            .iter()
            .any(|w| w.message.contains("Calibri") && w.para_idx == Some(1)),
        "expected textbox pPr Calibri drift at p1: {rep_tb:?}"
    );
    assert!(
        rep_tb
            .drift_warnings
            .iter()
            .any(|w| w.message.contains("Aptos") && w.para_idx == Some(1)),
        "expected textbox oMath Aptos drift at p1: {rep_tb:?}"
    );
    assert!(
        rep_tb
            .drift_warnings
            .iter()
            .all(|w| !w.message.contains("Segoe UI")),
        "whitespace-only textbox run should stay ignored: {rep_tb:?}"
    );
}

#[test]
fn multi_section_page_numbering_continuity_and_link_audit() {
    // 1. Clean front-matter: Cover (no header/footer) -> Roman front-matter -> Arabic body start=1 -> Landscape continuation.
    let clean_frontmatter = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Title Page</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Chapter 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Wide Table Appendix</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:footerReference w:type="default" r:id="rId3"/><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgNumType w:fmt="decimal"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let clean_idx = DocumentIndex::parse(clean_frontmatter).unwrap();
    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document(clean_frontmatter, &clean_idx, prof);
        assert!(
            issues.iter().all(|i| !matches!(
                i.code.as_str(),
                "PAG_RESTART_CONTINUITY" | "PAG_SECTION_LINK"
            )),
            "unexpected pagination continuity issue in {prof:?}: {issues:?}"
        );
    }

    // 1b. Clean Cover with titlePg + first-only header -> Arabic body start=1.
    let clean_cover_title_pg = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="first" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:titlePg/></w:sectPr></w:pPr><w:r><w:t>Cover</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Main Body</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_cover = DocumentIndex::parse(clean_cover_title_pg).unwrap();
    let issues_cover = lint_document(clean_cover_title_pg, &idx_cover, LintProfile::Nature);
    assert!(
        issues_cover.iter().all(|i| !matches!(
            i.code.as_str(),
            "PAG_RESTART_CONTINUITY" | "PAG_SECTION_LINK"
        )),
        "{issues_cover:?}"
    );

    // 2. Broken mid-body Arabic restart (w:start="1" in Chapter 2 after numbered Chapter 1).
    let mid_body_restart = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Chapter 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Chapter 2</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Chapter 3</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:footerReference w:type="default" r:id="rId3"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_mid = DocumentIndex::parse(mid_body_restart).unwrap();
    assert!(
        lint_document(mid_body_restart, &idx_mid, LintProfile::General)
            .iter()
            .all(|i| !matches!(
                i.code.as_str(),
                "PAG_RESTART_CONTINUITY" | "PAG_SECTION_LINK"
            ))
    );
    let mid_issues: Vec<_> = lint_document(mid_body_restart, &idx_mid, LintProfile::Academic)
        .into_iter()
        .filter(|i| i.code == "PAG_RESTART_CONTINUITY")
        .collect();
    assert_eq!(mid_issues.len(), 1, "{mid_issues:?}");
    assert_eq!(mid_issues[0].para_idx, Some(1));

    // 3. Roman -> decimal without w:start="1".
    let roman_missing_start = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Front Matter</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_rms = DocumentIndex::parse(roman_missing_start).unwrap();
    let rms_issues: Vec<_> = lint_document(roman_missing_start, &idx_rms, LintProfile::Nature)
        .into_iter()
        .filter(|i| i.code == "PAG_RESTART_CONTINUITY")
        .collect();
    assert_eq!(rms_issues.len(), 1, "{rms_issues:?}");
    assert!(rms_issues[0].message.contains("without w:start=\"1\""));

    // 4. Roman -> w:start="1" without w:fmt="decimal".
    let roman_missing_fmt = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="upperRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Preface</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:start="1"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_rmf = DocumentIndex::parse(roman_missing_fmt).unwrap();
    let rmf_issues: Vec<_> = lint_document(roman_missing_fmt, &idx_rmf, LintProfile::Submission)
        .into_iter()
        .filter(|i| i.code == "PAG_RESTART_CONTINUITY")
        .collect();
    assert_eq!(rmf_issues.len(), 1, "{rmf_issues:?}");
    assert!(rmf_issues[0].message.contains("without w:fmt=\"decimal\""));

    // 5. Suspected unintentional link-to-previous (no header/footer override alongside pgNumType transition or orientation change).
    let unlinked_missing_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:footerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Front Matter</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Body Portrait</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Landscape Appendix</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_link = DocumentIndex::parse(unlinked_missing_doc).unwrap();
    let link_issues: Vec<_> = lint_document(unlinked_missing_doc, &idx_link, LintProfile::Nature)
        .into_iter()
        .filter(|i| i.code == "PAG_SECTION_LINK")
        .collect();
    assert_eq!(link_issues.len(), 2, "{link_issues:?}");
    assert_eq!(link_issues[0].para_idx, Some(1));
    assert_eq!(link_issues[1].para_idx, None);
}

#[test]
fn stray_outline_lvl_captions_and_toc_pseudo_headings() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="caption"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // p0: genuine Heading1 -> clean
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/></w:pPr><w:r><w:t>1. Background</w:t></w:r></w:p>"#,
        // p1: Fig. N caption carrying stray outlineLvl -> FMT_STRAY_OUTLINE_LVL
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Fig. 1 | Observed anomalies.</w:t></w:r></w:p>"#,
        // p2: 表N caption carrying stray outlineLvl -> FMT_STRAY_OUTLINE_LVL
        r#"<w:p><w:pPr><w:pStyle w:val="Caption"/><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>表1 模型参数汇总</w:t></w:r></w:p>"#,
        // p3: long body paragraph carrying stray outlineLvl -> FMT_STRAY_OUTLINE_LVL
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Long body paragraph with stray outline level. It describes experimental setup across multiple models and seasons.</w:t></w:r></w:p>"#,
        // p4: short bold Normal pseudo-heading -> FMT_TOC_PSEUDO_HEADING
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1. Introduction</w:t></w:r></w:p>"#,
        // p5: short bold Normal pseudo-heading (sub-level) -> FMT_TOC_PSEUDO_HEADING
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1.1 Methods</w:t></w:r></w:p>"#,
        // p6: short bold Normal pseudo-heading (Chinese chapter) -> FMT_TOC_PSEUDO_HEADING
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>第一章 绪论</w:t></w:r></w:p>"#,
        // p7: non-bold Normal numbered item -> NOT pseudo-heading
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>1. Ordinary numbered sentence.</w:t></w:r></w:p>"#,
        // p8: bold Normal numbered item inside table -> NOT pseudo-heading
        r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1. Table Label</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        // p9: bold Normal bibliography entry -> NOT pseudo-heading
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>1. Smith, A. et al. Climate dynamics (2020).</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();

    let general = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::General);
    assert!(general.iter().all(|i| !matches!(
        i.code.as_str(),
        "FMT_STRAY_OUTLINE_LVL" | "FMT_TOC_PSEUDO_HEADING"
    )));

    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document_with_styles(doc, Some(styles), &idx, prof);
        let stray: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
            .map(|i| i.para_idx)
            .collect();
        assert_eq!(stray, vec![Some(1), Some(2), Some(3)], "{issues:?}");

        let pseudo: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FMT_TOC_PSEUDO_HEADING")
            .map(|i| i.para_idx)
            .collect();
        assert_eq!(pseudo, vec![Some(4), Some(5), Some(6)], "{issues:?}");
    }
}

#[test]
fn toc_style_drift_audits_tabs_and_os_fonts_only_when_toc_field_present() {
    let styles_drifted = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="微软雅黑"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC2"><w:name w:val="toc 2"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="PingFang SC"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC3"><w:name w:val="toc 3"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun"/></w:rPr></w:style>"#,
        r#"</w:styles>"#,
    );

    // 1. Without a TOC field, TOC_STYLE_DRIFT must NOT fire even when styles_xml defines drifted TOC1/TOC2.
    let doc_no_toc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Body text without a table of contents.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_no_toc = DocumentIndex::parse(doc_no_toc).unwrap();
    let issues_no_toc = lint_document_with_styles(
        doc_no_toc,
        Some(styles_drifted),
        &idx_no_toc,
        LintProfile::Academic,
    );
    assert!(
        issues_no_toc.iter().all(|i| i.code != "TOC_STYLE_DRIFT"),
        "{issues_no_toc:?}"
    );

    // 2. With a TOC field (including inside an SDT container), drifted TOC1 (no dot-leader tab + OS font)
    //    and TOC2 (OS font only) fire TOC_STYLE_DRIFT, while clean TOC3 passes.
    let doc_with_sdt_toc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val="Table of Contents"/></w:docPartObj></w:sdtPr><w:sdtContent>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1. Introduction</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"</w:sdtContent></w:sdt>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_toc = DocumentIndex::parse(doc_with_sdt_toc).unwrap();
    assert!(
        lint_document_with_styles(
            doc_with_sdt_toc,
            Some(styles_drifted),
            &idx_toc,
            LintProfile::General
        )
        .iter()
        .all(|i| i.code != "TOC_STYLE_DRIFT")
    );
    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues =
            lint_document_with_styles(doc_with_sdt_toc, Some(styles_drifted), &idx_toc, prof);
        let toc_issues: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "TOC_STYLE_DRIFT")
            .collect();
        assert_eq!(toc_issues.len(), 2, "{toc_issues:?}");
        assert!(toc_issues.iter().any(|i| i.snippet == "TOC1"
            && i.message.contains("dot-leader")
            && i.message.contains("Calibri")
            && i.message.contains("微软雅黑")));
        assert!(
            toc_issues
                .iter()
                .any(|i| i.snippet == "TOC2" && i.message.contains("PingFang SC"))
        );
        assert!(toc_issues.iter().all(|i| i.snippet != "TOC3"));
    }

    // 3. Hardened TOC 1..3 styles produce zero TOC_STYLE_DRIFT warnings.
    let styles_clean = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC2"><w:name w:val="toc 2"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC3"><w:name w:val="toc 3"/><w:basedOn w:val="Normal"/><w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9026"/></w:tabs></w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun" w:cs="Times New Roman"/></w:rPr></w:style>"#,
        r#"</w:styles>"#,
    );
    let clean_issues = lint_document_with_styles(
        doc_with_sdt_toc,
        Some(styles_clean),
        &idx_toc,
        LintProfile::Nature,
    );
    assert!(
        clean_issues.iter().all(|i| i.code != "TOC_STYLE_DRIFT"),
        "{clean_issues:?}"
    );
}

#[test]
fn field_update_on_open_flags_truthy_update_fields_and_dirty_attrs_in_academic_profiles() {
    let dirty_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:fldSimple w:instr="PAGE" w:dirty="1"><w:r><w:t>1</w:t></w:r></w:fldSimple></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let settings_true = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#;
    let settings_bare = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields/></w:settings>"#;
    let settings_on = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="on"/></w:settings>"#;
    let settings_false = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="false"/></w:settings>"#;

    let idx_dirty = DocumentIndex::parse(dirty_doc).unwrap();
    // Inactive in General profile
    assert!(
        lint_document_with_settings(
            dirty_doc,
            None,
            None,
            Some(settings_true),
            &idx_dirty,
            LintProfile::General
        )
        .iter()
        .all(|i| i.code != "FIELD_UPDATE_ON_OPEN")
    );

    // Active in Academic, Nature, Submission
    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document_with_settings(
            dirty_doc,
            None,
            None,
            Some(settings_true),
            &idx_dirty,
            prof,
        );
        let field_issues: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "FIELD_UPDATE_ON_OPEN")
            .collect();
        assert_eq!(field_issues.len(), 2, "{field_issues:?}");
        assert!(
            field_issues
                .iter()
                .all(|i| i.severity == LintSeverity::Warning
                    && i.message.contains("wordx sanitize --clear-update-fields"))
        );
    }

    // Truthy variants in settings.xml
    assert_eq!(
        lint_settings_update_fields(settings_bare, LintProfile::Academic).len(),
        1
    );
    assert_eq!(
        lint_settings_update_fields(settings_on, LintProfile::Nature).len(),
        1
    );
    assert!(lint_settings_update_fields(settings_false, LintProfile::Submission).is_empty());

    // Clean doc (only w:dirty="false" and comment/text mentions) produces zero warnings
    let clean_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="false"/></w:r><w:r><w:t>w:dirty="true"</w:t></w:r></w:p>"#,
        r#"</w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#,
    );
    let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
    let clean_issues = lint_document_with_settings(
        clean_doc,
        None,
        None,
        Some(settings_false),
        &idx_clean,
        LintProfile::Academic,
    );
    assert!(
        clean_issues
            .iter()
            .all(|i| i.code != "FIELD_UPDATE_ON_OPEN")
    );
}

#[test]
fn w005_exempts_bib_fields_bib_styles_and_page_ranges() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="ZoteroBibliography"><w:name w:val="Zotero Bibliography"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Bibliography1"><w:name w:val="Bibliography 1"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // p0..=p1: Multi-paragraph ZOTERO_BIBL field with ASCII page numbers 1999-2049 & 1800-1820
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Smith, A. Journal 12, 1999-2049 (2020).</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Jones, B. Archive 4, 1800-1820 (2021).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // p2: EndNoteReflist
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Lee, C. Review 8, 1999-2049 (2022).</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // p3: NoteExpressBib
        r#"<w:p><w:fldSimple w:instr=" ADDIN NoteExpressBib "><w:r><w:t>Chen, D. Study 5, 1999-2049 (2023).</w:t></w:r></w:fldSimple></w:p>"#,
        // p4..=p6: Bibliography / ZoteroBibliography / Bibliography1 styled paragraphs
        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>Wang, E. Report 3, 1999-2049 (2019).</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="ZoteroBibliography"/></w:pPr><w:r><w:t>Zhou, F. Survey 7, 1999-2049 (2018).</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography1"/></w:pPr><w:r><w:t>Lin, G. Notes 9, 1999-2049 (2017).</w:t></w:r></w:p>"#,
        // p7..=p12: Body prose page-range markers exempt
        r#"<w:p><w:r><w:t>Journal 12: 1999-2049.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>第12期：1999-2049。</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>See Smith (2020, p. 1999-2049) for details.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>See Smith (2020, pp. 1999-2049) for details.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Refer to page  1999-2049 in the appendix.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Refer to pages 1999-2049 in the appendix.</w:t></w:r></w:p>"#,
        // p13: Page range first, then genuine prose year range -> MUST still warn on 1990-2020!
        r#"<w:p><w:r><w:t>See pp. 1999-2049 for data spanning 1990-2020.</w:t></w:r></w:p>"#,
        // p14: Classic prose year range -> MUST warn!
        r#"<w:p><w:r><w:t>From 1990-2020 observations increased.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document_with_styles(doc, Some(styles), &idx, prof);
        let w005: Vec<_> = issues.iter().filter(|i| i.code == "W005").collect();
        assert_eq!(w005.len(), 2, "unexpected W005 findings: {w005:?}");
        assert_eq!(w005[0].para_idx, Some(13));
        assert_eq!(w005[0].snippet, "1990-2020");
        assert_eq!(w005[1].para_idx, Some(14));
        assert_eq!(w005[1].snippet, "1990-2020");
    }
}

#[test]
fn cjk_table_fit_text_detects_tc_fit_text_and_run_spacing_scaling() {
    let bad_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl>"#,
        r#"<w:tr>"#,
        // Cell 0 (p0): <w:tcFitText/> with CJK text -> triggers
        r#"<w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/></w:rPr><w:t>指标名称</w:t></w:r></w:p></w:tc>"#,
        // Cell 1 (p1): CJK run with hardcoded w:spacing != 0 and w:w != 100 -> triggers
        r#"<w:tc><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:spacing w:val="-10"/><w:w w:val="85"/></w:rPr><w:t>观测数据</w:t></w:r></w:p></w:tc>"#,
        // Cell 2 (p2): <w:tcFitText/> with Latin-only text -> must NOT trigger
        r#"<w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>Metric</w:t></w:r></w:p></w:tc>"#,
        // Cell 3 (p3): Latin run with w:spacing="-10" inside table -> must NOT trigger
        r#"<w:tc><w:p><w:r><w:rPr><w:spacing w:val="-10"/><w:w w:val="85"/></w:rPr><w:t>Value</w:t></w:r></w:p></w:tc>"#,
        r#"</w:tr>"#,
        r#"</w:tbl>"#,
        // p4: CJK run outside table with w:spacing="-10" -> must NOT trigger CJK_TABLE_FIT_TEXT
        r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:spacing w:val="-10"/></w:rPr><w:t>表外中文正文。</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_bad = DocumentIndex::parse(bad_doc).unwrap();
    assert!(
        lint_document(bad_doc, &idx_bad, LintProfile::General)
            .iter()
            .all(|i| i.code != "CJK_TABLE_FIT_TEXT")
    );

    for prof in [
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let issues = lint_document(bad_doc, &idx_bad, prof);
        let hits: Vec<_> = issues
            .iter()
            .filter(|i| i.code == "CJK_TABLE_FIT_TEXT")
            .collect();
        assert_eq!(
            hits.len(),
            2,
            "expected 2 CJK_TABLE_FIT_TEXT hits: {hits:?}"
        );
        assert!(hits.iter().all(|i| i.severity == LintSeverity::Warning
            && i.message.contains("wordx table props --fit-text false")
            && i.message.contains("wordx format text --clear-char-spacing")));
        assert!(hits.iter().any(|i| i.para_idx == Some(0)));
        assert!(hits.iter().any(|i| i.para_idx == Some(1)));
    }

    // Clean counterpart: tcFitText disabled (w:val="0" or absent), w:spacing="0", w:w="100".
    let clean_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr>"#,
        r#"<w:tc><w:tcPr><w:tcFitText w:val="0"/></w:tcPr><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/></w:rPr><w:t>指标名称</w:t></w:r></w:p></w:tc>"#,
        r#"<w:tc><w:p><w:r><w:rPr><w:rFonts w:eastAsia="宋体"/><w:spacing w:val="0"/><w:w w:val="100"/></w:rPr><w:t>观测数据</w:t></w:r></w:p></w:tc>"#,
        r#"</w:tr></w:tbl>"#,
        r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_clean = DocumentIndex::parse(clean_doc).unwrap();
    let clean_issues = lint_document(clean_doc, &idx_clean, LintProfile::Nature);
    assert!(
        clean_issues.iter().all(|i| i.code != "CJK_TABLE_FIT_TEXT"),
        "{clean_issues:?}"
    );
}

#[test]
fn font_mojibake_detects_all_gbk_garbled_fonts_across_doc_styles_and_font_table() {
    let cases = [
        ("瀹嬩綋", "宋体"),
        ("榛戜綋", "黑体"),
        ("妤蜂綋", "楷体"),
        ("浠垮畫", "仿宋"),
        ("寰蒋闆呴粦", "微软雅黑"),
        ("鍗庢枃涓畫", "华文中宋"),
        ("鍗庢枃瀹嬩綋", "华文宋体"),
        ("鍗庢枃妤蜂綋", "华文楷体"),
        ("鍗庢枃浠垮畫", "华文仿宋"),
        ("绛夌嚎", "等线"),
        ("闅朵功", "隶书"),
        ("骞煎渾", "幼圆"),
        ("鏂板畫浣", "新宋体"),
        ("鏂板畫浣?", "新宋体"),
    ];
    for (garbled, expected) in cases {
        assert_eq!(
            detect_mojibake_font(garbled),
            Some(expected),
            "failed mapping for {garbled}"
        );
    }
    assert_eq!(detect_mojibake_font("宋体"), None);
    assert_eq!(detect_mojibake_font("Times New Roman"), None);

    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="瀹嬩綋" w:eastAsia="瀹嬩綋"/></w:rPr><w:t>第一段</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="瀹嬩綋" w:cs="榛戜綋"/></w:rPr><w:t>第二段</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="鏂板畫浣搱"/></w:rPr><w:t>第三段</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:styleId="Normal"><w:rPr><w:rFonts w:eastAsia="瀹嬩綋" w:hAnsi="妤蜂綋"/></w:rPr></w:style>"#,
        r#"</w:styles>"#,
    );
    let ft_xml = concat!(
        r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:font w:name="Times New Roman"/>"#,
        r#"<w:font w:name="瀹嬩綋"><w:charset w:val="86"/></w:font>"#,
        r#"<w:font w:name="寰蒋闆呴粦"/>"#,
        r#"</w:fonts>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    for prof in [
        LintProfile::General,
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        let doc_styles_issues: Vec<_> = lint_document_with_styles(doc, Some(styles), &idx, prof)
            .into_iter()
            .filter(|i| i.code == "FONT_MOJIBAKE")
            .collect();
        // 3 distinct garbled fonts in document.xml + 2 distinct garbled fonts in styles.xml = 5
        assert_eq!(
            doc_styles_issues.len(),
            5,
            "expected 5 FONT_MOJIBAKE issues for {prof:?}: {doc_styles_issues:?}"
        );
        assert!(
            doc_styles_issues
                .iter()
                .all(|i| i.severity == LintSeverity::Warning)
        );
        // Document "瀹嬩綋" occurs 3 times (ascii + eastAsia in p0, eastAsia in p1)
        assert!(doc_styles_issues.iter().any(|i| {
            i.para_idx == Some(0)
                && i.message.contains("word/document.xml")
                && i.message.contains("瀹嬩綋")
                && i.message.contains("3 occurrence(s)")
                && i.message.contains("宋体")
                && i.message
                    .contains(r#"wordx format text <file> --replace-font "瀹嬩綋=宋体""#)
        }));
        // Prefix "鏂板畫浣搱" -> "新宋体"
        assert!(doc_styles_issues.iter().any(|i| {
            i.para_idx == Some(2)
                && i.message.contains("鏂板畫浣搱")
                && i.message.contains("新宋体")
        }));
        // Styles "妤蜂綋" -> "楷体"
        assert!(doc_styles_issues.iter().any(|i| {
            i.para_idx.is_none()
                && i.message.contains("word/styles.xml")
                && i.message.contains("妤蜂綋")
                && i.message.contains("楷体")
        }));

        let ft_issues: Vec<_> = lint_font_table_parts(
            Some(ft_xml),
            None,
            doc,
            Some(styles),
            &["word/document.xml".to_string()],
            prof,
        )
        .into_iter()
        .filter(|i| i.code == "FONT_MOJIBAKE")
        .collect();
        assert_eq!(ft_issues.len(), 2, "{ft_issues:?}");
        assert!(ft_issues.iter().any(|i| {
            i.message.contains("word/fontTable.xml")
                && i.message.contains("瀹嬩綋")
                && i.message.contains("宋体")
        }));
        assert!(ft_issues.iter().any(|i| {
            i.message.contains("word/fontTable.xml")
                && i.message.contains("寰蒋闆呴粦")
                && i.message.contains("微软雅黑")
        }));
    }

    // Clean fonts produce zero FONT_MOJIBAKE issues.
    let clean_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体"/></w:rPr><w:t>正常中文</w:t></w:r></w:p></w:body></w:document>"#;
    let clean_ft = r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:font w:name="Times New Roman"/><w:font w:name="宋体"/></w:fonts>"#;
    let clean_idx = DocumentIndex::parse(clean_doc).unwrap();
    assert!(
        lint_document(clean_doc, &clean_idx, LintProfile::Academic)
            .iter()
            .all(|i| i.code != "FONT_MOJIBAKE")
    );
    assert!(
        lint_font_table_parts(
            Some(clean_ft),
            None,
            clean_doc,
            None,
            &[],
            LintProfile::Academic
        )
        .iter()
        .all(|i| i.code != "FONT_MOJIBAKE")
    );
}

#[test]
fn w001_ignores_nbsp_and_flags_ascii_xml_whitespace() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        "<w:p><w:r><w:t>\u{00A0}</w:t></w:r><w:r><w:t>alpha\u{00A0}</w:t></w:r></w:p>",
        r#"<w:p><w:r><w:t> leading</w:t></w:r><w:r><w:t>trailing </w:t></w:r></w:p>"#,
        "<w:p><w:r><w:t>\t</w:t></w:r></w:p>",
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let w001: Vec<_> = lint_document(doc, &idx, LintProfile::General)
        .into_iter()
        .filter(|i| i.code == "W001")
        .collect();
    assert_eq!(w001.len(), 3, "{w001:?}");
    assert!(w001.iter().all(|i| i.para_idx != Some(0)));
    assert_eq!(
        w001.iter().filter(|i| i.para_idx == Some(1)).count(),
        2,
        "{w001:?}"
    );
    assert_eq!(
        w001.iter().filter(|i| i.para_idx == Some(2)).count(),
        1,
        "{w001:?}"
    );
}

#[test]
fn fmt_stray_outline_lvl_exempts_numbered_normal_headings() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // p0: Normal-styled numbered heading -> exempt
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>4.1 Regional Analysis</w:t></w:r></w:p>"#,
        // p1: Normal-styled Chinese chapter heading -> exempt
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>第一章 绪论</w:t></w:r></w:p>"#,
        // p2: prose with stray outlineLvl -> flagged
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>4.1 Regional analysis shows significant changes across simulations.</w:t></w:r></w:p>"#,
        // p3: caption with stray outlineLvl -> flagged
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Fig. 2 | Regional anomalies.</w:t></w:r></w:p>"#,
        // p4: empty para with stray outlineLvl -> flagged
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr></w:p>"#,
        // p5: numbered heading text inside table -> flagged
        r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>4.1 Regional Analysis</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        // p6: list fragment with stray outlineLvl -> flagged
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(1) First sub-item</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);
    let stray: Vec<_> = issues
        .iter()
        .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(
        stray,
        vec![Some(2), Some(3), Some(4), Some(5), Some(6)],
        "{issues:?}"
    );
}

#[test]
fn fmt_stray_outline_lvl_exempts_cjk_numbered_headings() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // p0..p6: CJK Chinese numeral & fullwidth-dot / ideographic-comma headings -> exempt
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>一、研究背景与意义</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>（一）区域气候特征</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(二) 试验设计与方法</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1．引言</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1.1． 数据来源与预处理</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1．2 模型对比分析</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1、主要结论</w:t></w:r></w:p>"#,
        // p7..p9: sentence ending in 。, Arabic list item, and table caption -> still flagged
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>一、上述方法在多个模式中均适用。</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>(1) 列表子项说明</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>表1 试验参数设置</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);
    let stray: Vec<_> = issues
        .iter()
        .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(stray, vec![Some(7), Some(8), Some(9)], "{issues:?}");
}

#[test]
fn acr001_exempts_keywords_paragraphs() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Synthetic Hadley circulation (HC) and sea surface temperature (SST) variability.</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Keywords: Hadley circulation; sea surface temperature</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>  KEY WORDS：Hadley circulation; sea surface temperature</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Keyword: Hadley circulation</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>关键词：Hadley circulation；sea surface temperature</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>关键字: Hadley circulation</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>關鍵詞：Hadley circulation；sea surface temperature</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Index Terms: Hadley circulation, sea surface temperature</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Keywords are related to Hadley circulation in this sentence.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let acr001: Vec<_> = lint_document(doc, &idx, LintProfile::Academic)
        .into_iter()
        .filter(|i| i.code == "ACR001")
        .collect();
    assert_eq!(acr001.len(), 1, "{acr001:?}");
    assert_eq!(acr001[0].para_idx, Some(8));
    assert!(is_keywords_para("關鍵詞：氣候變化"));
    assert!(is_keywords_para("關鍵字: 氣候變化"));
    assert!(is_keywords_para("Index Terms: Climate diagnostics"));
    assert!(!is_keywords_para("Index Terms are listed below."));
}

#[test]
fn flags_legacy_compatibility_mode_and_degraded_quote_fields() {
    let doc_with_omml = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><w:t>Eq:</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_omml = DocumentIndex::parse(doc_with_omml).unwrap();

    let settings_11 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/></w:compat></w:settings>"#;
    let settings_12 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/></w:compat></w:settings>"#;
    let settings_15 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#;

    let i11 = lint_document_with_settings(
        doc_with_omml,
        None,
        None,
        Some(settings_11),
        &idx_omml,
        LintProfile::General,
    );
    assert!(i11.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

    let i12 = lint_document_with_settings(
        doc_with_omml,
        None,
        None,
        Some(settings_12),
        &idx_omml,
        LintProfile::Academic,
    );
    assert!(i12.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

    let i15 = lint_document_with_settings(
        doc_with_omml,
        None,
        None,
        Some(settings_15),
        &idx_omml,
        LintProfile::Academic,
    );
    assert!(!i15.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

    // Legacy mode without equations should NOT emit COMPAT_LEGACY_MODE
    let doc_no_eq = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Plain prose.</w:t></w:r></w:p></w:body></w:document>"#;
    let idx_no_eq = DocumentIndex::parse(doc_no_eq).unwrap();
    let i_plain = lint_document_with_settings(
        doc_no_eq,
        None,
        None,
        Some(settings_11),
        &idx_no_eq,
        LintProfile::Academic,
    );
    assert!(!i_plain.iter().any(|i| i.code == "COMPAT_LEGACY_MODE"));

    // Degraded QUOTE equationxml field (complex field + fldSimple)
    let doc_quote = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> QUOTE "equationxml" \* MERGEFORMAT </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[eq]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:fldSimple w:instr=" QUOTE &quot;hello&quot; "><w:r><w:t>hello</w:t></w:r></w:fldSimple></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_quote = DocumentIndex::parse(doc_quote).unwrap();
    let iq = lint_document_with_settings(
        doc_quote,
        None,
        None,
        Some(settings_15),
        &idx_quote,
        LintProfile::General,
    );
    let degraded: Vec<_> = iq
        .iter()
        .filter(|i| i.code == "OMML_DEGRADED_QUOTE")
        .collect();
    assert_eq!(degraded.len(), 1, "{iq:?}");
    assert_eq!(degraded[0].para_idx, Some(0));
}

#[test]
fn consolidated_lint_scan_and_styles_cache_match_standalone_parsers_across_all_profiles() {
    let styles_xml = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
        r#"<w:docDefaults>"#,
        r#"<w:rPrDefault><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="SimSun"/><w:sz w:val="24"/></w:rPr></w:rPrDefault>"#,
        r#"<w:pPrDefault><w:pPr><w:widowControl/></w:pPr></w:pPrDefault>"#,
        r#"</w:docDefaults>"#,
        r#"<w:style w:type="paragraph" w:styleId="Normal" w:default="1"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:sz w:val="32"/></w:rPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="TOC1"><w:name w:val="toc 1"/><w:basedOn w:val="Normal"/><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="20"/></w:rPr></w:style>"#,
        r#"<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/><w:bottom w:val="single" w:sz="4"/></w:tblBorders></w:tblPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="MojibakeStyle"><w:name w:val="Mojibake"/><w:rPr><w:rFonts w:eastAsia="ËÎÌå"/></w:rPr></w:style>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:style w:type="paragraph" w:styleId="ChoiceStyle"><w:name w:val="Choice"/></w:style></mc:Choice><mc:Fallback><w:style w:type="paragraph" w:styleId="FallbackDecoy"><w:name w:val="FallbackDecoy"/><w:rPr><w:rFonts w:ascii="DecoyFallbackFont"/></w:rPr></w:style></mc:Fallback></mc:AlternateContent>"#,
        r#"</w:styles>"#,
    );

    let doc_xml = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
        r#"<w:body>"#,
        // p0: Heading1 with pPrChange decoy
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:pPrChange w:id="1" w:author="A"><w:pPr><w:pageBreakBefore/><w:keepNext w:val="0"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
        // p1: W001 spacing + visible OS-specific font + empty-run decoy font + rPrChange decoy + mojibake font + mc:Fallback decoys
        r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="ËÎÌå"/><w:rPrChange w:id="2" w:author="A"><w:rPr><w:rFonts w:ascii="OldTrackedFont"/></w:rPr></w:rPrChange></w:rPr><w:t>Hello</w:t></w:r><w:r><w:rPr><w:rFonts w:ascii="EmptyRunOnlyFont"/></w:rPr></w:r><w:r><w:t>world</w:t></w:r><mc:AlternateContent><mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="FallbackOnlyFont"/><w:vertAlign w:val="superscript"/></w:rPr><w:fldChar w:fldCharType="begin" w:dirty="true"/><w:t>99</w:t></w:r><w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p><w:r><w:t>fallback sdt</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt></mc:Fallback></mc:AlternateContent></w:p>"#,
        // p2: dirty fldChar and fldSimple + superscripts (naked citation + leak + balanced field)
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText> REF _Ref1 </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:fldSimple w:instr=" PAGE " w:dirty="1"><w:r><w:t>1</w:t></w:r></w:fldSimple><w:r><w:t>See prior work</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t> and also</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3 and</w:t></w:r></w:p>"#,
        // p3: nested w:sdt
        r#"<w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p><w:r><w:t>Nested SDT body</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt>"#,
        // p4: paragraph-level sectPr (section break 1) with sectPrChange decoy
        r#"<w:p><w:pPr><w:keepLines/><w:sectPr><w:pgNumType w:start="1"/><w:sectPrChange w:id="3" w:author="A"><w:sectPr><w:pgNumType w:start="9"/></w:sectPr></w:sectPrChange></w:sectPr></w:pPr><w:r><w:t>Section break paragraph</w:t></w:r></w:p>"#,
        // Table using TableGrid style
        r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/></w:tblPr><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        // Body-level sectPr with docGrid, footnotePr, endnotePr, and restarted page numbering
        r#"<w:sectPr><w:pgNumType w:start="1"/><w:docGrid w:type="lines" w:linePitch="312"/><w:footnotePr><w:numFmt w:val="decimal"/></w:footnotePr><w:endnotePr><w:numFmt w:val="lowerRoman"/></w:endnotePr></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );

    let font_table_xml = r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:font w:name="Times New Roman"/></w:fonts>"#;
    let settings_xml = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#;
    let pkg_parts = vec![
        "word/document.xml".to_string(),
        "word/styles.xml".to_string(),
        "word/settings.xml".to_string(),
        "word/fontTable.xml".to_string(),
    ];

    let idx = DocumentIndex::parse(doc_xml).unwrap();
    let styles_cache = StylesLintCache::parse(Some(styles_xml));

    // 1. Verify StylesLintCache matches every standalone styles scanner.
    let standalone_rt = crate::styles::parse_styles_runtime_catalog(styles_xml).unwrap();
    let cached_rt = styles_cache
        .runtime_catalog
        .as_ref()
        .expect("runtime catalog should parse");
    assert_eq!(
        cached_rt.default_paragraph_style_id,
        standalone_rt.default_paragraph_style_id
    );
    assert_eq!(cached_rt.styles.len(), standalone_rt.styles.len());

    let mut pag_scanner = styles_cache::StylesPaginationScanner::default();
    let mut tbl_scanner = styles_cache::BorderedTableStylesScanner::default();
    let mut toc_scanner = styles_cache::TocStylesScanner::default();
    let mut s_reader = Reader::from_str(styles_xml);
    s_reader.config_mut().trim_text(false);
    while let Ok(ev) = s_reader.read_event() {
        if matches!(ev, Event::Eof) {
            break;
        }
        pag_scanner.on_event(&ev);
        tbl_scanner.on_event(&ev);
        toc_scanner.on_event(&ev);
    }
    let standalone_pag = pag_scanner.finish();
    assert_eq!(
        styles_cache.pagination.default_keep_next,
        standalone_pag.default_keep_next
    );
    assert_eq!(
        styles_cache.pagination.default_widow_control,
        standalone_pag.default_widow_control
    );
    assert_eq!(
        styles_cache.pagination.styles.len(),
        standalone_pag.styles.len()
    );
    for (id, node) in &standalone_pag.styles {
        let cached = styles_cache
            .pagination
            .styles
            .get(id)
            .expect("cached pagination style should exist");
        assert_eq!(cached.name, node.name);
        assert_eq!(cached.based_on, node.based_on);
        assert_eq!(cached.outline_lvl, node.outline_lvl);
        assert_eq!(cached.keep_next, node.keep_next);
        assert_eq!(cached.widow_control, node.widow_control);
    }
    assert_eq!(styles_cache.bordered_table_styles, tbl_scanner.finish());
    let standalone_toc = toc_scanner.finish();
    assert_eq!(
        styles_cache.toc_catalog.default_ascii,
        standalone_toc.default_ascii
    );
    assert_eq!(
        styles_cache.toc_catalog.default_hansi,
        standalone_toc.default_hansi
    );
    assert_eq!(
        styles_cache.toc_catalog.default_east_asia,
        standalone_toc.default_east_asia
    );
    assert_eq!(
        styles_cache.toc_catalog.default_cs,
        standalone_toc.default_cs
    );
    assert!(
        !styles_cache
            .toc_catalog
            .styles
            .contains_key("FallbackDecoy")
    );
    assert_eq!(
        styles_cache.toc_catalog.styles.len(),
        standalone_toc.styles.len()
    );
    for (id, node) in &styles_cache.toc_catalog.styles {
        let standalone = standalone_toc
            .styles
            .get(id)
            .expect("active toc style should exist in standalone");
        assert_eq!(node.name, standalone.name);
        assert_eq!(node.based_on, standalone.based_on);
        assert_eq!(node.font_ascii, standalone.font_ascii);
        assert_eq!(node.font_hansi, standalone.font_hansi);
        assert_eq!(node.font_east_asia, standalone.font_east_asia);
        assert_eq!(
            node.has_right_dot_leader_tab,
            standalone.has_right_dot_leader_tab
        );
        assert_eq!(node.clears_tabs, standalone.clears_tabs);
    }

    let issue_tuples =
        |v: &[LintIssue]| -> Vec<(String, LintSeverity, Option<usize>, String, String)> {
            v.iter()
                .map(|i| {
                    (
                        i.code.clone(),
                        i.severity,
                        i.para_idx,
                        i.message.clone(),
                        i.snippet.clone(),
                    )
                })
                .collect()
        };

    // 2. Verify parity across all four lint profiles and check exact scan counts.
    for profile in [
        LintProfile::General,
        LintProfile::Academic,
        LintProfile::Nature,
        LintProfile::Submission,
    ] {
        reset_lint_scan_counters();
        let cache = StylesLintCache::parse(Some(styles_xml));
        let scan = LintXmlScan::scan(doc_xml, &idx, &cache, profile);

        let consolidated_doc = lint_document_with_scan(
            doc_xml,
            None,
            Some(settings_xml),
            &idx,
            &cache,
            &scan,
            profile,
        );
        let consolidated_refusal = lint_word_windows_refusal_parts_with_scan(
            &pkg_parts,
            Some(settings_xml),
            None,
            None,
            &[],
            true,
            &scan,
        );
        let consolidated_fonts = lint_font_table_parts_with_scan(
            Some(font_table_xml),
            None,
            &cache,
            &scan,
            &pkg_parts,
            profile,
        );
        let counts = lint_scan_counters();
        assert_eq!(
            counts.doc_xml_scans, 1,
            "profile={profile:?} expected 1 doc_xml scan, got {counts:?}"
        );
        assert_eq!(
            counts.styles_xml_scans, 1,
            "profile={profile:?} expected 1 styles_xml scan, got {counts:?}"
        );
        assert_eq!(
            counts.inline_para_ppr_scans, 0,
            "profile={profile:?} expected 0 inline para pPr scans, got {counts:?}"
        );

        // Compare inline para pagination for every paragraph against standalone scanner.
        for p in &idx.paragraphs {
            let mut p_reader = Reader::from_str(p.span.slice(doc_xml));
            p_reader.config_mut().trim_text(false);
            let mut p_scanner = xml_scan::InlineParaPaginationScanner::with_capacity(1);
            while let Ok(ev) = p_reader.read_event() {
                if matches!(ev, Event::Eof) {
                    break;
                }
                p_scanner.on_event(&ev);
            }
            let standalone_inline = p_scanner.paragraphs.into_iter().next().unwrap_or_default();
            let cached_inline = scan
                .inline_para_pagination
                .get(p.index)
                .copied()
                .unwrap_or_default();
            assert_eq!(cached_inline.keep_next, standalone_inline.keep_next);
            assert_eq!(cached_inline.widow_control, standalone_inline.widow_control);
            assert_eq!(cached_inline.outline_lvl, standalone_inline.outline_lvl);
        }

        // Academic / Nature / Submission profile-specific scan fields.
        if matches!(
            profile,
            LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
        ) {
            // Compare dirty fields helper against standalone DirtyFieldScanner.
            let mut d_reader = Reader::from_str(doc_xml);
            d_reader.config_mut().trim_text(false);
            let mut d_scanner = xml_scan::DirtyFieldScanner::default();
            loop {
                let ev_start = d_reader.buffer_position() as usize;
                let ev = d_reader.read_event();
                let ev_end = d_reader.buffer_position() as usize;
                match ev {
                    Ok(Event::Eof) | Err(_) => break,
                    Ok(ev) => d_scanner.on_event(&ev, doc_xml, ev_start, ev_end),
                }
            }
            let mut standalone_dirty = Vec::new();
            emit_dirty_fields_on_open(
                d_scanner.dirty_field_count,
                d_scanner.first_dirty_para,
                &d_scanner.first_dirty_snippet,
                &mut standalone_dirty,
            );
            let mut scan_dirty = Vec::new();
            emit_dirty_fields_on_open(
                scan.dirty_field_count,
                scan.first_dirty_para,
                &scan.first_dirty_snippet,
                &mut scan_dirty,
            );
            assert_eq!(
                issue_tuples(&scan_dirty),
                issue_tuples(&standalone_dirty),
                "dirty field parity for {profile:?}"
            );

            // Compare section page numbering audit against standalone wrapper.
            let standalone_sections = crate::layout::audit_section_page_numbering(doc_xml).unwrap();
            let scan_sections = crate::layout::audit_section_page_numbering_with_slots(
                doc_xml,
                &scan.body_section_slots,
            )
            .unwrap();
            assert_eq!(
                scan_sections, standalone_sections,
                "section audit parity for {profile:?}"
            );

            // Compare superscript findings against standalone XML scanner.
            let standalone_sup =
                wordx_cite::scan_superscript_findings_in_part("word/document.xml", doc_xml, &idx);
            let scan_sup = evaluate_superscript_findings_from_runs(
                "word/document.xml",
                doc_xml,
                &idx,
                &scan.sup_paragraphs,
            );
            assert_eq!(
                scan_sup, standalone_sup,
                "superscript parity for {profile:?}"
            );
        }

        // Compare refusal parts & font table parts against standalone wrappers.
        let standalone_refusal = lint_word_windows_refusal_parts(
            &pkg_parts,
            doc_xml,
            Some(settings_xml),
            None,
            None,
            &[],
            true,
        );
        assert_eq!(
            issue_tuples(&consolidated_refusal),
            issue_tuples(&standalone_refusal),
            "refusal parts parity for {profile:?}"
        );

        let standalone_fonts = lint_font_table_parts(
            Some(font_table_xml),
            None,
            doc_xml,
            Some(styles_xml),
            &pkg_parts,
            profile,
        );
        assert_eq!(
            issue_tuples(&consolidated_fonts),
            issue_tuples(&standalone_fonts),
            "font table parity for {profile:?}"
        );

        // Compare lint_document_with_settings wrapper output.
        let wrapper_doc = lint_document_with_settings(
            doc_xml,
            Some(styles_xml),
            None,
            Some(settings_xml),
            &idx,
            profile,
        );
        assert_eq!(
            issue_tuples(&consolidated_doc),
            issue_tuples(&wrapper_doc),
            "lint_document_with_settings parity for {profile:?}"
        );
    }
}

#[test]
fn academic_lint_mixed_case_styles_based_on_and_none_fallback() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="TITLE"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="CAPTION"><w:name w:val="My CAPTION Style"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="BodyCopy"><w:name w:val="Body Text"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/><w:keepNext/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="CustomSectionHead"><w:name w:val="Custom Section Head"/><w:basedOn w:val="Heading1"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="BibRef"><w:name w:val="Bibliography"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // p0: Title style with caps on unit text -> exempt from FMT_HIDDEN_ALL_CAPS
        r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>Wind speed 10 m/s in panel (a)</w:t></w:r></w:p>"#,
        // p1: CAPTION style with inline outlineLvl -> FMT_STRAY_OUTLINE_LVL
        r#"<w:p><w:pPr><w:pStyle w:val="CAPTION"/><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>1.2 Overview of sensor layout</w:t></w:r></w:p>"#,
        // p2: Body Text (via style name) bold numbered pseudo-heading -> FMT_TOC_PSEUDO_HEADING
        r#"<w:p><w:pPr><w:pStyle w:val="BodyCopy"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>2.1 Experimental Setup</w:t></w:r></w:p>"#,
        // p3: Heading1 -> exempt from FMT_STRAY_OUTLINE_LVL and FMT_HIDDEN_ALL_CAPS
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>1. Methods in kg</w:t></w:r></w:p>"#,
        // p4: CustomSectionHead basedOn Heading1 -> inherits heading classification
        r#"<w:p><w:pPr><w:pStyle w:val="CustomSectionHead"/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:rPr><w:caps/></w:rPr><w:t>2. Results in m/s</w:t></w:r></w:p>"#,
        // p5: Bibliography style under active docGrid linePitch without snapToGrid=0 -> CJK_LAYOUT_DRIFT
        r#"<w:p><w:pPr><w:pStyle w:val="BibRef"/></w:pPr><w:r><w:t>Smith, R. (2022). Thermal solver convergence. J. Numer. Methods, 12, 10-20.</w:t></w:r></w:p>"#,
        // p6: No styleId and no default paragraph style in styles.xml -> None fallback (is_normal_like = true, is_heading = false)
        r#"<w:p><w:pPr><w:outlineLvl w:val="2"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Unstyled paragraph with stray outline level.</w:t></w:r></w:p>"#,
        // p7: No styleId and no default paragraph style -> bold numbered pseudo-heading -> FMT_TOC_PSEUDO_HEADING
        r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>3.1 Unstyled Pseudo Heading</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, Some(styles), &idx, LintProfile::Academic);

    assert!(
        issues.iter().all(|i| i.code != "FMT_HIDDEN_ALL_CAPS"),
        "Title, Heading1, and basedOn Heading1 should be exempt from FMT_HIDDEN_ALL_CAPS: {issues:?}"
    );
    let stray: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "FMT_STRAY_OUTLINE_LVL")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(
        stray,
        vec![Some(1), Some(6)],
        "stray outlineLvl: {issues:?}"
    );

    let pseudo: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "FMT_TOC_PSEUDO_HEADING")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(
        pseudo,
        vec![Some(2), Some(7)],
        "pseudo-heading detection: {issues:?}"
    );

    let drift: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "CJK_LAYOUT_DRIFT")
        .map(|i| i.para_idx)
        .collect();
    assert_eq!(drift, vec![Some(5)], "bibliography drift: {issues:?}");
}

#[test]
fn academic_nomenclature_parenthetical_guards_and_unparenthesized_bounceback() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        // p0: declares acronym (ANS), symbol (ψ), and triggers ACR002 with '('
        r#"<w:p><w:r><w:t>Adaptive Numerical Solver (ANS) stabilizes damping ratio (ψ) across sample(s).</w:t></w:r></w:p>"#,
        // p1: no ASCII '(' at all (only full-width '（'), but repeats declared phrase -> ACR001 must still fire; no ACR002/SYM001
        r#"<w:p><w:r><w:t>Later sections evaluate adaptive numerical solver under damping ratio （ψ） for sample（s）.</w:t></w:r></w:p>"#,
        // p2: repeats parenthetical symbol with '(' -> SYM001 must fire
        r#"<w:p><w:r><w:t>We recompute damping ratio (ψ) with ANS in the final stage.</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document(doc, &idx, LintProfile::Academic);

    let acr001: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "ACR001")
        .map(|i| i.para_idx)
        .collect();
    let acr002: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "ACR002")
        .map(|i| i.para_idx)
        .collect();
    let sym001: Vec<Option<usize>> = issues
        .iter()
        .filter(|i| i.code == "SYM001")
        .map(|i| i.para_idx)
        .collect();

    assert_eq!(acr001, vec![Some(1)], "ACR001 issues: {issues:?}");
    assert_eq!(acr002, vec![Some(0)], "ACR002 issues: {issues:?}");
    assert_eq!(sym001, vec![Some(2)], "SYM001 issues: {issues:?}");
}
